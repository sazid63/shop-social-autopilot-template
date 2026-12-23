// =============================================================================
// Two posting loops a day, one new video per shop per loop (fixed UTC). Example UTC schedule for two posting windows:
//   loop "a"  16:00 UTC
//   loop "b"  23:00 UTC
// Who makes them (each one backs up the others, so nothing depends on one machine):
//   LAPTOP  05:00 UTC makes BOTH loops with Z-Image pictures when it is on.
//   KAGGLE  `fill-slots kaggle` at 12:20 UTC plans loop "a" picture packs for the free GPU.
//   GITHUB  makes loop "a" at 14:20/15:20 UTC (Kaggle pictures, else stock clips) and loop "b"
//           at 21:20/22:20 UTC (stock clips), only for slots still empty.
// Cloud way for loop "a": `fill-slots kaggle` researches the idea and writes a pack with
// packs/<id>/pending.json (picture prompts); the Kaggle GPU notebook draws the pictures and
// writes plan.json; then `fill-slots github` turns the finished pack into the video. If the
// pictures are not ready PACK_WAIT_MIN before the loop, GitHub uses stock clips instead.
//
// B2 marker per shop + loop:  slots/<shop>/<YYYY-MM-DD>-<loop>.json
//   status "making" (claim, with time), "done" (video id, title, page), "failed" (error, tries)
// The video itself goes to videos/<id>.mp4 and its posts to schedule/... (cloud_post.rs).
// =============================================================================

use crate::hosting::{b2_get, b2_list, b2_put_bytes, B2};
use crate::models::{ShopConfig, VideoConcept, ALL_SHOPS};
use crate::shortform::pick::PastShort;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

pub const LOOPS: [(&str, u32); 2] = [("a", 16), ("b", 23)];
/// A run that starts up to this many minutes after the loop start may still make it
/// (posts accept being up to 6 h late), so a late GitHub run does not leave a gap.
const LATE_OK_MIN: i64 = 30;
/// A "making" claim older than this is treated as dead (the machine stopped).
const CLAIM_MINUTES: i64 = 90;
const MAX_TRIES: u32 = 3;
/// Minutes the Parent Shop shop posts after Beauty.
const PARENT_OFFSET_MIN: i64 = 30;
/// A Kaggle pack without pictures yet is made with stock clips once the loop is this close.
const PACK_WAIT_MIN: i64 = 90;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    Laptop,
    Github,
    /// Plans loop "a" packs for the Kaggle GPU (runs on GitHub, makes no video itself).
    Kaggle,
}

impl Role {
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "laptop" => Some(Role::Laptop),
            "github" => Some(Role::Github),
            "kaggle" => Some(Role::Kaggle),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Role::Laptop => "laptop",
            Role::Github => "github",
            Role::Kaggle => "kaggle",
        }
    }
    /// The loop this machine owns.
    fn own_loop(self) -> &'static str {
        if self == Role::Github { "b" } else { "a" }
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct SlotMarker {
    pub shop: String,
    pub date: String,
    #[serde(rename = "loop")]
    pub loop_id: String,
    pub status: String, // packed | making | done | failed
    pub by: String,
    pub video_id: String,
    pub title: String,
    pub target_path: String,
    pub error: String,
    pub tries: u32,
    pub updated_at: String,
    /// Style of the made video (hook, hook pattern, format), so the next ideas avoid repeats.
    #[serde(default)]
    pub hook: String,
    #[serde(default)]
    pub hook_pattern: String,
    #[serde(default)]
    pub format: String,
    /// Instagram/TikTok versions made for this video, as `PastShort` markers
    /// ("platform:pattern:format:part"), so the next picks rotate hooks and formats.
    #[serde(default)]
    pub shorts: Vec<String>,
}

fn b2() -> Result<B2, String> {
    B2::from_env().ok_or_else(|| "B2 keys missing".to_string())
}

pub fn marker_key(shop: &str, date: NaiveDate, loop_id: &str) -> String {
    format!("slots/{}/{}-{}.json", shop, date.format("%Y-%m-%d"), loop_id)
}

/// When loop `loop_id` of `date` starts for `shop` (UTC).
pub fn loop_start(date: NaiveDate, loop_id: &str, shop: &str) -> DateTime<Utc> {
    let hour = LOOPS.iter().find(|(l, _)| *l == loop_id).map(|(_, h)| *h).unwrap_or(6);
    let base = date.and_hms_opt(hour, 0, 0).unwrap().and_utc();
    if shop == "parent" { base + Duration::minutes(PARENT_OFFSET_MIN) } else { base }
}

/// Should this machine make the video for this loop now?
/// Own loop: from 20 h before its start until LATE_OK_MIN after. Other machine's loop:
/// only as a backup, from 9 h before until LATE_OK_MIN after, and only if still empty.
/// The laptop treats both loops as its own: its GPU pictures beat GitHub's stock clips.
pub fn wanted(role: Role, loop_id: &str, start: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let lead = start - now;
    if role == Role::Kaggle && loop_id != role.own_loop() {
        return false; // Kaggle never backs up the GitHub loop
    }
    let own = loop_id == role.own_loop() || role == Role::Laptop;
    let max = if own { Duration::hours(20) } else { Duration::hours(9) };
    lead >= -Duration::minutes(LATE_OK_MIN) && lead <= max
}

pub enum Next {
    Make,
    Skip(&'static str),
    GiveUp,
}

/// What to do with a loop, given its marker (if any).
pub fn next_step(m: Option<&SlotMarker>, now: DateTime<Utc>) -> Next {
    let Some(m) = m else { return Next::Make };
    match m.status.as_str() {
        "done" => Next::Skip("done"),
        "making" => {
            let at = DateTime::parse_from_rfc3339(&m.updated_at).map(|t| t.with_timezone(&Utc)).unwrap_or(now);
            if now - at < Duration::minutes(CLAIM_MINUTES) { Next::Skip("being made") } else if m.tries >= MAX_TRIES { Next::GiveUp } else { Next::Make }
        }
        _ => if m.tries >= MAX_TRIES { Next::GiveUp } else { Next::Make },
    }
}

async fn save(client: &reqwest::Client, b2: &B2, m: &SlotMarker) -> Result<(), String> {
    let date = NaiveDate::parse_from_str(&m.date, "%Y-%m-%d").map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(m).map_err(|e| e.to_string())?;
    b2_put_bytes(client, b2, bytes, &marker_key(&m.shop, date, &m.loop_id), "application/json").await
}

async fn load(client: &reqwest::Client, b2: &B2, key: &str) -> Option<SlotMarker> {
    serde_json::from_slice(&b2_get(client, b2, key).await.ok()?).ok()
}

/// Titles and pages of this shop's last videos (from B2), to avoid repeats.
async fn history(client: &reqwest::Client, b2: &B2, shop: &str) -> (Vec<String>, Vec<String>, Vec<crate::research::PastStyle>) {
    let mut keys = b2_list(client, b2, &format!("slots/{}/", shop)).await.unwrap_or_default();
    keys.sort();
    let mut titles = Vec::new();
    let mut paths = Vec::new();
    let mut styles = Vec::new();
    for k in keys.iter().rev().take(20) {
        if let Some(m) = load(client, b2, k).await {
            if m.status == "done" || m.status == "packed" {
                if !m.title.is_empty() { titles.push(m.title.clone()); }
                if !m.target_path.is_empty() { paths.push(m.target_path.clone()); }
                if !m.hook.is_empty() || !m.format.is_empty() {
                    styles.push(crate::research::PastStyle { hook: m.hook, pattern: m.hook_pattern, format: m.format });
                }
            }
        }
    }
    // newest last, like the local store
    styles.reverse();
    (titles, paths, styles)
}

/// Pure: the Instagram/TikTok versions recorded in markers (oldest first), as `PastShort`s.
fn shorts_from_markers(markers: &[SlotMarker]) -> Vec<PastShort> {
    let mut out = Vec::new();
    for m in markers {
        let Ok(date) = NaiveDate::parse_from_str(&m.date, "%Y-%m-%d") else { continue };
        for text in &m.shorts {
            if let Some(p) = PastShort::parse(date, text) {
                out.push(p);
            }
        }
    }
    out
}

/// Past Instagram/TikTok versions of this shop (from the same markers `history` reads, but
/// 64 of them so the 30-day limits see the whole month). Oldest first.
async fn short_history(client: &reqwest::Client, b2: &B2, shop: &str) -> Vec<PastShort> {
    let mut keys = b2_list(client, b2, &format!("slots/{}/", shop)).await.unwrap_or_default();
    keys.sort();
    let start = keys.len().saturating_sub(64);
    let mut markers = Vec::new();
    for k in &keys[start..] {
        if let Some(m) = load(client, b2, k).await {
            if m.status == "done" {
                markers.push(m);
            }
        }
    }
    shorts_from_markers(&markers)
}

/// Video id -> (title, hook, hook pattern, format) of this shop's last `n` made videos,
/// so the performance report can tell which styles got views.
pub async fn recent_styles(client: &reqwest::Client, b2: &B2, shop: &str, n: usize) -> std::collections::HashMap<String, (String, String, String, String)> {
    let mut keys = b2_list(client, b2, &format!("slots/{}/", shop)).await.unwrap_or_default();
    keys.sort();
    let mut out = std::collections::HashMap::new();
    for k in keys.iter().rev().take(n) {
        if let Some(m) = load(client, b2, k).await {
            if m.status == "done" && !m.video_id.is_empty() {
                out.insert(m.video_id, (m.title, m.hook, m.hook_pattern, m.format));
            }
        }
    }
    out
}

/// Research one video, make it, upload it and schedule its posts. Returns (video id, concept).
async fn make_one(client: &reqwest::Client, b2: &B2, role: Role, shop: &ShopConfig, start: DateTime<Utc>, packed: Option<&SlotMarker>) -> Result<(String, VideoConcept), String> {
    // A Kaggle pack for this loop: use its idea, and its pictures when they are ready.
    let pack = match packed {
        Some(m) if !m.video_id.is_empty() => Some(load_pack(client, b2, &m.video_id).await?),
        _ => None,
    };
    let concept = match &pack {
        Some((c, _)) => c.clone(),
        None => {
            let (titles, paths, styles) = history(client, b2, shop.id).await;
            let concepts = crate::research::research_shop_avoiding(client, shop, &titles, &paths, &styles).await?;
            concepts.into_iter().next().ok_or("research gave no usable idea")?
        }
    };
    let id = concept.id.clone();
    crate::logger::info(&format!("slots: making '{}' ({}) on {}", concept.title, shop.id, role.name()));

    let ready_plan = pack.and_then(|(_, plan)| plan);
    let (_, path) = if let Some(plan) = ready_plan {
        let dir = std::env::temp_dir().join(format!("sma-slot-{}", id.chars().take(8).collect::<String>()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let r = async {
            for v in &plan {
                for (f, _) in crate::video::shot_files(v) {
                    let bytes = b2_get(client, b2, &format!("packs/{}/{}", id, f)).await?;
                    std::fs::write(dir.join(&f), bytes).map_err(|e| e.to_string())?;
                }
            }
            crate::video::make_video(client, &concept, Some((&plan, &dir))).await
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        r?
    } else if packed.is_some() {
        crate::logger::warn(&format!("slots: Kaggle pictures for '{}' not ready, using the Z-Image Space or stock clips", concept.title));
        crate::video::make_video(client, &concept, None).await?
    } else if role == Role::Laptop && crate::comfy::enabled() {
        let dir = std::env::temp_dir().join(format!("sma-slot-{}", id.chars().take(8).collect::<String>()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let r = async {
            let plan = crate::video::plan_visuals(client, &concept, &dir).await?;
            crate::video::make_video(client, &concept, Some((&plan, &dir))).await
        }
        .await;
        crate::comfy::stop();
        let _ = std::fs::remove_dir_all(&dir);
        r?
    } else {
        crate::video::make_video(client, &concept, None).await?
    };
    check_video(&path)?;

    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let info = serde_json::json!({
        "concept_id": concept.id, "shop": concept.shop, "title": concept.title,
        "made_by": role.name(), "made_at": Utc::now().to_rfc3339(),
    });
    b2_put_bytes(client, b2, info.to_string().into_bytes(), &format!("videos/{}.json", id), "application/json").await?;
    b2_put_bytes(client, b2, bytes, &format!("videos/{}.mp4", id), "video/mp4").await?;

    // Instagram + TikTok get their own version (study of 15-18 Dec). Every failure here only
    // drops that platform: the shared video above is still scheduled for all of them.
    let mut concept = concept;
    add_short_versions(client, b2, &mut concept, &id, start.date_naive()).await;
    crate::cloud_post::schedule_at(client, b2, &concept, &id, start).await?;
    Ok((id, concept))
}

/// Instagram + TikTok get their own version (study of 15-18 Dec). Used by every path that
/// makes a video (fill-slots on laptop/github, render-packs). Every failure only drops that
/// platform: the shared video is still scheduled for all of them.
pub async fn add_short_versions(client: &reqwest::Client, b2: &B2, concept: &mut VideoConcept, id: &str, today: chrono::NaiveDate) {
    if !crate::shortform::enabled(&concept.shop) {
        return;
    }
    let past = short_history(client, b2, &concept.shop).await;
    let variants = crate::shortform::run::make_variants(client, concept, &past, today).await;
    let mut rendered: Vec<crate::models::ShortForm> = Vec::new();
    for mut sf in variants {
        match render_short(client, b2, concept, id, &sf).await {
            Ok(key) => {
                sf.video_key = key;
                rendered.push(sf);
            }
            Err(e) => crate::logger::warn(&format!("slots: {} version of '{}' skipped, the shared video is used: {}", sf.platform, concept.title, e)),
        }
    }
    if crate::comfy::enabled() {
        crate::comfy::stop();
    }
    concept.short_forms = rendered;
}

/// Render one Instagram/TikTok version, check its length, upload it. Returns its storage key.
async fn render_short(client: &reqwest::Client, b2: &B2, concept: &VideoConcept, id: &str, sf: &crate::models::ShortForm) -> Result<String, String> {
    let f = crate::shortform::rules::format(&sf.platform, &sf.format).ok_or_else(|| format!("unknown format '{}'", sf.format))?;
    let path = crate::video::make_short_video(client, concept, sf).await?;
    let r = check_video_range(&path, f.min_s - 1.0, f.max_s + 3.0);
    let uploaded = match r {
        Ok(()) => {
            let key = format!("videos/{}-{}.mp4", id, sf.platform);
            match std::fs::read(&path) {
                Ok(bytes) => b2_put_bytes(client, b2, bytes, &key, "video/mp4").await.map(|_| key),
                Err(e) => Err(e.to_string()),
            }
        }
        Err(e) => Err(e),
    };
    uploaded
}

/// The pack's idea, plus its plan once Kaggle has drawn every picture (plan.json written).
async fn load_pack(client: &reqwest::Client, b2: &B2, id: &str) -> Result<(VideoConcept, Option<Vec<crate::video::ShotVisual>>), String> {
    let base = format!("packs/{}", id);
    let concept: VideoConcept = serde_json::from_slice(&b2_get(client, b2, &format!("{}/concept.json", base)).await?)
        .map_err(|e| format!("bad concept.json: {}", e))?;
    let plan = match b2_get(client, b2, &format!("{}/plan.json", base)).await {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(_) => None,
    };
    Ok((concept, plan))
}

/// Kaggle role: research one idea and leave a pack for the Kaggle GPU notebook. B2:
///   packs/<id>/concept.json, packs/<id>/pending.json {id, plan, pictures:[PictureJob]}
/// The notebook draws pic<i>.png and writes plan.json (= pending.plan) last.
/// If no picture is needed (all stock), plan.json is written right away.
async fn pack_one(client: &reqwest::Client, b2: &B2, shop: &ShopConfig, date: NaiveDate, loop_id: &str) -> Result<String, String> {
    let (titles, paths, styles) = history(client, b2, shop.id).await;
    let concepts = crate::research::research_shop_avoiding(client, shop, &titles, &paths, &styles).await?;
    let concept = concepts.into_iter().next().ok_or("research gave no usable idea")?;
    let (plan, pictures) = crate::video::plan_pictures(client, &concept).await;
    let base = format!("packs/{}", concept.id);
    b2_put_bytes(client, b2, serde_json::to_vec_pretty(&concept).map_err(|e| e.to_string())?, &format!("{}/concept.json", base), "application/json").await?;
    let pending = serde_json::json!({ "id": concept.id, "shop": shop.id, "plan": plan, "pictures": pictures });
    b2_put_bytes(client, b2, serde_json::to_vec_pretty(&pending).map_err(|e| e.to_string())?, &format!("{}/pending.json", base), "application/json").await?;
    if pictures.is_empty() {
        b2_put_bytes(client, b2, serde_json::to_vec_pretty(&plan).map_err(|e| e.to_string())?, &format!("{}/plan.json", base), "application/json").await?;
    }
    let m = SlotMarker {
        shop: shop.id.into(),
        date: date.format("%Y-%m-%d").to_string(),
        loop_id: loop_id.into(),
        status: "packed".into(),
        by: "kaggle".into(),
        video_id: concept.id.clone(),
        title: concept.title.clone(),
        target_path: concept.target_path.clone(),
        error: String::new(),
        tries: 0,
        updated_at: Utc::now().to_rfc3339(),
        hook: concept.hook.clone(),
        hook_pattern: concept.hook_pattern.clone(),
        format: concept.format.clone(),
        shorts: Vec::new(),
    };
    save(client, b2, &m).await?;
    Ok(format!("{} {}-{}: packed '{}' ({} picture(s) for Kaggle)", shop.id, date, loop_id, concept.title, pictures.len()))
}

/// Quality gate: a real file, 15-60 s long, with sound (make_video already checks loudness).
fn check_video(path: &std::path::Path) -> Result<(), String> {
    let size = std::fs::metadata(path).map_err(|e| format!("no video file: {}", e))?.len();
    if size < 200_000 {
        return Err(format!("video file is too small ({} bytes)", size));
    }
    if let Some(secs) = crate::video::duration_secs(path) {
        if !(15.0..=60.0).contains(&secs) {
            return Err(format!("video is {:.1} s long (must be 15-60 s)", secs));
        }
    }
    Ok(())
}

/// Like `check_video` for an Instagram/TikTok version: a real file whose length is within min_s..max_s.
fn check_video_range(path: &std::path::Path, min_s: f32, max_s: f32) -> Result<(), String> {
    let size = std::fs::metadata(path).map_err(|e| format!("no video file: {}", e))?.len();
    if size < 100_000 {
        return Err(format!("video file is too small ({} bytes)", size));
    }
    if let Some(secs) = crate::video::duration_secs(path) {
        if !(min_s..=max_s).contains(&secs) {
            return Err(format!("video is {:.1} s long (must be {:.0}-{:.0} s)", secs, min_s, max_s));
        }
    }
    Ok(())
}

/// Make every loop video this machine should make now. One line per action.
/// How many loop videos `fill(role)` would really make right now (nothing is made).
/// GitHub uses it to skip installing ffmpeg/voice tools when a make run has no work.
pub async fn todo(role: Role) -> Result<usize, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let now = Utc::now();
    let today = now.date_naive();
    let mut n = 0;
    for date in [today - Duration::days(1), today, today + Duration::days(1)] {
        for (loop_id, _) in LOOPS {
            for shop in crate::models::active_shops() {
                let start = loop_start(date, loop_id, shop.id);
                if !wanted(role, loop_id, start, now) {
                    continue;
                }
                let old = load(&client, &b2, &marker_key(shop.id, date, loop_id)).await;
                if role == Role::Kaggle {
                    if old.is_none() { n += 1; }
                    continue;
                }
                if let Some(m) = old.as_ref().filter(|m| m.status == "packed") {
                    let ready = b2_get(&client, &b2, &format!("packs/{}/plan.json", m.video_id)).await.is_ok();
                    if ready || start - now <= Duration::minutes(PACK_WAIT_MIN) { n += 1; }
                    continue;
                }
                if matches!(next_step(old.as_ref(), now), Next::Make) { n += 1; }
            }
        }
    }
    Ok(n)
}

pub async fn fill(role: Role) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let now = Utc::now();
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let today = now.date_naive();
    for date in [today - Duration::days(1), today, today + Duration::days(1)] {
        for (loop_id, _) in LOOPS {
            for shop in crate::models::active_shops() {
                let start = loop_start(date, loop_id, shop.id);
                if !wanted(role, loop_id, start, now) {
                    continue;
                }
                let key = marker_key(shop.id, date, loop_id);
                let old = load(&client, &b2, &key).await;
                let packed = old.as_ref().filter(|m| m.status == "packed").cloned();
                if role == Role::Kaggle {
                    if old.is_some() {
                        lines.push(format!("{} {}-{}: already {}", shop.id, date, loop_id, old.as_ref().map(|m| m.status.as_str()).unwrap_or("")));
                        continue;
                    }
                    match pack_one(&client, &b2, shop, date, loop_id).await {
                        Ok(line) => lines.push(line),
                        Err(e) => {
                            let msg = format!("{} pack for {} loop {} (kaggle) failed: {}", shop.name, date, loop_id, e);
                            crate::logger::error(&msg);
                            problems.push(msg);
                        }
                    }
                    continue;
                }
                if let Some(m) = &packed {
                    // Give Kaggle time to draw; close to the loop, make it anyway (stock if needed).
                    let ready = b2_get(&client, &b2, &format!("packs/{}/plan.json", m.video_id)).await.is_ok();
                    if !ready && start - now > Duration::minutes(PACK_WAIT_MIN) {
                        lines.push(format!("{} {}-{}: waiting for Kaggle pictures", shop.id, date, loop_id));
                        continue;
                    }
                }
                let step = if packed.is_some() { Next::Make } else { next_step(old.as_ref(), now) };
                match step {
                    Next::Skip(why) => {
                        lines.push(format!("{} {}-{}: {}", shop.id, date, loop_id, why));
                        continue;
                    }
                    Next::GiveUp => {
                        lines.push(format!("{} {}-{}: gave up after {} tries", shop.id, date, loop_id, MAX_TRIES));
                        continue;
                    }
                    Next::Make => {}
                }
                let mut m = old.unwrap_or_default();
                m.shop = shop.id.into();
                m.date = date.format("%Y-%m-%d").to_string();
                m.loop_id = loop_id.into();
                m.status = "making".into();
                m.by = role.name().into();
                m.tries += 1;
                m.error.clear();
                m.updated_at = Utc::now().to_rfc3339();
                save(&client, &b2, &m).await?;
                match make_one(&client, &b2, role, shop, start, packed.as_ref()).await {
                    Ok((id, c)) => {
                        m.status = "done".into();
                        m.video_id = id;
                        m.title = c.title.clone();
                        m.target_path = c.target_path.clone();
                        m.hook = c.hook.clone();
                        m.hook_pattern = c.hook_pattern.clone();
                        m.format = c.format.clone();
                        m.shorts = c.short_forms.iter().map(|s| PastShort {
                            date,
                            platform: s.platform.clone(),
                            pattern: s.hook_pattern.clone(),
                            format: s.format.clone(),
                            series_part: s.series_part,
                        }.to_marker()).collect();
                        lines.push(format!("{} {}-{}: made '{}', posts from {}", shop.id, date, loop_id, c.title, start.format("%Y-%m-%d %H:%M UTC")));
                    }
                    Err(e) => {
                        m.status = "failed".into();
                        m.error = e.clone();
                        let msg = format!("{} video for {} loop {} ({}) failed, try {}/{}: {}", shop.name, date, loop_id, role.name(), m.tries, MAX_TRIES, e);
                        crate::logger::error(&msg);
                        problems.push(msg);
                    }
                }
                m.updated_at = Utc::now().to_rfc3339();
                save(&client, &b2, &m).await?;
            }
        }
    }
    if !problems.is_empty() {
        crate::telegram::alert(&client, &problems.join("\n")).await;
        lines.push(format!("PROBLEMS: {}", problems.join("; ")));
    }
    if lines.is_empty() {
        lines.push("nothing to make right now".into());
    }
    Ok(lines)
}

/// Owner view: the loops of yesterday, today and tomorrow and their state.
pub async fn status() -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let today = Utc::now().date_naive();
    let mut lines = Vec::new();
    for date in [today - Duration::days(1), today, today + Duration::days(1)] {
        for (loop_id, _) in LOOPS {
            for shop in crate::models::active_shops() {
                let start = loop_start(date, loop_id, shop.id);
                let m = load(&client, &b2, &marker_key(shop.id, date, loop_id)).await;
                let state = match &m {
                    Some(m) => format!("{} by {} (try {}) '{}' {}", m.status, m.by, m.tries, m.title, m.error),
                    None => "not made yet".into(),
                };
                lines.push(format!("{} {} loop {} @ {}: {}", shop.id, date, loop_id, start.format("%H:%M UTC"), state));
            }
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn loops_are_at_us_friendly_utc_times() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        assert_eq!(loop_start(d, "a", "beauty"), at("2026-11-25T16:00:00Z"));
        assert_eq!(loop_start(d, "b", "beauty"), at("2026-11-25T23:00:00Z"));
        assert_eq!(loop_start(d, "a", "parent"), at("2026-11-25T16:30:00Z"));
        let s = NaiveDate::from_ymd_opt(2026, 7, 1).unwrap(); // no summer-time shift
        assert_eq!(loop_start(s, "b", "beauty"), at("2026-07-01T23:00:00Z"));
    }

    #[test]
    fn each_machine_makes_its_own_loop_and_backs_up_the_other() {
        let a = at("2026-11-26T16:00:00Z");
        let b = at("2026-11-26T23:00:00Z");
        // Laptop at 05:00 UTC makes both loops of the day.
        assert!(wanted(Role::Laptop, "a", a, at("2026-11-26T05:00:00Z")));
        assert!(wanted(Role::Laptop, "b", b, at("2026-11-26T05:00:00Z")));
        // GitHub make runs for loop a (14:20, 15:20) step in when it is still empty.
        assert!(wanted(Role::Github, "a", a, at("2026-11-26T14:20:00Z")));
        assert!(wanted(Role::Github, "a", a, at("2026-11-26T15:50:00Z")));
        // ...but not at 05:00, 11 h before: the laptop and Kaggle get their chance first.
        assert!(!wanted(Role::Github, "a", a, at("2026-11-26T05:00:00Z")));
        // A run 20 min late may still make it; 40 min late is too late.
        assert!(wanted(Role::Github, "a", a, at("2026-11-26T16:20:00Z")));
        assert!(!wanted(Role::Github, "a", a, at("2026-11-26T16:40:00Z")));
        // Loop b is GitHub's own: its 21:20/22:20 runs, and early from 14:20 on.
        assert!(wanted(Role::Github, "b", b, at("2026-11-26T21:20:00Z")));
        assert!(wanted(Role::Github, "b", b, at("2026-11-26T14:20:00Z")));
    }

    #[test]
    fn claims_and_retries() {
        let now = at("2026-11-25T10:00:00Z");
        let mut m = SlotMarker { status: "making".into(), tries: 1, updated_at: "2026-11-25T09:30:00Z".into(), ..Default::default() };
        assert!(matches!(next_step(Some(&m), now), Next::Skip(_)));
        m.updated_at = "2026-11-25T07:00:00Z".into();
        assert!(matches!(next_step(Some(&m), now), Next::Make));
        m.status = "failed".into();
        m.tries = 3;
        assert!(matches!(next_step(Some(&m), now), Next::GiveUp));
        m.status = "done".into();
        assert!(matches!(next_step(Some(&m), now), Next::Skip("done")));
        assert!(matches!(next_step(None, now), Next::Make));
    }

    #[test]
    fn posts_are_staggered_from_the_loop_start() {
        let c = VideoConcept { shop: "beauty".into(), title: "t".into(), ..Default::default() };
        let jobs = crate::cloud_post::plan_posts_at(&c, "v1", at("2026-11-25T13:00:00Z"));
        assert_eq!(jobs.len(), 11); // Beauty YouTube has its own reviewed queue.
        // Facebook moves to US evening (+9 h); everything else stays in the loop hour.
        assert!(jobs.iter().filter(|j| crate::publish::platform_key(&j.platform) != "facebook").all(|j| j.scheduled_time_utc.starts_with("2026-11-25T13:")));
        let fb = jobs.iter().find(|j| crate::publish::platform_key(&j.platform) == "facebook").unwrap();
        assert!(fb.scheduled_time_utc.starts_with("2026-11-25T22:05"), "{}", fb.scheduled_time_utc);
        // Loop "b" (23:00 UTC) Facebook stays put.
        let late = crate::cloud_post::plan_posts_at(&c, "v2", at("2026-11-25T23:00:00Z"));
        let fb_b = late.iter().find(|j| crate::publish::platform_key(&j.platform) == "facebook").unwrap();
        assert!(fb_b.scheduled_time_utc.starts_with("2026-11-25T23:05"), "{}", fb_b.scheduled_time_utc);
    }

    #[test]
    fn kaggle_only_plans_loop_a() {
        let start = loop_start(NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(), "a", "beauty");
        let now = start - Duration::hours(3);
        assert!(wanted(Role::Kaggle, "a", start, now));
        let start_b = loop_start(NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(), "b", "beauty");
        assert!(!wanted(Role::Kaggle, "b", start_b, start_b - Duration::hours(1)));
        assert_eq!(Role::parse("kaggle"), Some(Role::Kaggle));
        assert_eq!(Role::Kaggle.own_loop(), "a");
    }

    #[test]
    fn disabled_platforms() {
        assert!(crate::cloud_post::platform_disabled("parent:facebook, beauty:tiktok", "parent", "facebook"));
        assert!(!crate::cloud_post::platform_disabled("parent:facebook", "beauty", "facebook"));
        assert!(crate::cloud_post::platform_disabled("*:pinterest", "beauty", "pinterest"));
    }

    #[test]
    fn old_markers_without_shorts_still_parse() {
        let json = r#"{"shop":"beauty","date":"2026-12-10","loop":"a","status":"done","by":"laptop","video_id":"v1","title":"t","target_path":"/products/x","error":"","tries":1,"updated_at":"2026-12-10T16:00:00Z"}"#;
        let m: SlotMarker = serde_json::from_str(json).unwrap();
        assert!(m.shorts.is_empty());
        assert!(m.hook.is_empty());
    }

    #[test]
    fn shorts_round_trip_through_a_marker() {
        let m = SlotMarker { shorts: vec!["instagram:ranking:list:0".into()], ..Default::default() };
        let back: SlotMarker = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(back.shorts, m.shorts);
    }

    #[test]
    fn short_history_reads_markers_oldest_first_and_skips_bad_entries() {
        let m1 = SlotMarker { date: "2026-12-10".into(), shorts: vec!["instagram:ranking:list:0".into(), "tiktok:series:series:2".into()], ..Default::default() };
        let m2 = SlotMarker { date: "2026-12-11".into(), shorts: vec!["garbage".into(), "tiktok:versus:face-off:0".into()], ..Default::default() };
        let m3 = SlotMarker { date: "not-a-date".into(), shorts: vec!["tiktok:versus:face-off:0".into()], ..Default::default() };
        let got = shorts_from_markers(&[m1, m2, m3]);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].platform, "instagram");
        assert_eq!(got[1].series_part, 2);
        assert_eq!(got[2].date, NaiveDate::from_ymd_opt(2026, 12, 11).unwrap());
        assert_eq!(got[2].to_marker(), "tiktok:versus:face-off:0");
    }

    #[test]
    fn short_video_range_check_rejects_missing_and_tiny_files() {
        let missing = std::path::Path::new("definitely-not-here.mp4");
        assert!(check_video_range(missing, 6.0, 15.0).unwrap_err().contains("no video file"));
        let tiny = std::env::temp_dir().join("sma-slots-tiny-test.mp4");
        std::fs::write(&tiny, b"x").unwrap();
        assert!(check_video_range(&tiny, 6.0, 15.0).unwrap_err().contains("too small"));
        let _ = std::fs::remove_file(&tiny);
    }
}
