// =============================================================================
// Posting from GitHub. All state lives in the private B2 bucket:
//   schedule/<shop>/<YYYY-MM-DD>/<video_id>.json   PublishJobs for one video (made by render-packs)
//   posted/<job_id>.json                           what happened to one post
// A post is "claimed" (status "posting", written to B2) BEFORE it is sent, so a run that
// dies half way never posts twice: a stuck "posting" record is marked "check-by-hand".
// PUBLISH_MODE=dry pretends to post (nothing is sent to any platform).
// =============================================================================

use crate::hosting::{b2_get, b2_list, b2_list_checked, b2_put_bytes, b2_signed_link_for, B2};
use crate::models::{next_platform_slot, Platform, PublishJob, VideoConcept};
use crate::platforms::Outcome;
use crate::publish::{caption_for, link_for, platform_key, MAX_LATE_HOURS};
use serde::{Deserialize, Serialize};

/// Platforms posted from GitHub.
const CLOUD_PLATFORMS: [Platform; 12] = [Platform::Instagram, Platform::Facebook, Platform::Pinterest, Platform::TikTok, Platform::YouTube, Platform::Bluesky, Platform::Threads, Platform::Telegram, Platform::Mastodon, Platform::Pixelfed, Platform::Tumblr, Platform::Dailymotion];
const MAX_TRIES: u32 = 4;
const CLAIM_MINUTES: i64 = 30;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PostRecord {
    pub job_id: String,
    pub video_id: String,
    pub shop: String,
    pub platform: String,
    /// posting | posted | dry | retry | failed | skipped | expired | check-by-hand
    pub status: String,
    #[serde(default)]
    pub post_id: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tries: u32,
    pub updated_at: String,
}

impl PostRecord {
    fn is_final(&self) -> bool {
        !matches!(self.status.as_str(), "retry" | "posting")
    }
}

fn b2() -> Result<B2, String> {
    B2::from_env().ok_or_else(|| "B2 keys missing".to_string())
}

/// B2 key of a schedule file.
pub fn schedule_key(shop: &str, day: &str, video_id: &str) -> String {
    format!("schedule/{}/{}/{}.json", shop, day, video_id)
}

/// Make the PublishJobs for one finished video. `slot` = how many videos this shop
/// already has scheduled that day (each gets a later time).
pub fn plan_posts(c: &VideoConcept, video_id: &str, slot: u32, now: chrono::DateTime<chrono::Utc>) -> Vec<PublishJob> {
    let offset = if c.shop == "parent" { 30 } else { 0 };
    CLOUD_PLATFORMS
        .iter()
        .filter(|p| !crate::beauty_yt::scoped(&c.shop, p))
        .map(|p| {
            let when = next_platform_slot(now, platform_key(p), slot, offset);
            let mut j = PublishJob::new(video_id, &c.shop, p.clone(), &c.title, &c.description, c.hashtags.clone(), &when.to_rfc3339());
            j.status = "scheduled".into();
            j.target_path = c.target_path.clone();
            j.hook = c.hook.clone();
            j.comment_question = c.comment_question.clone();
            j.keywords = c.keywords.clone();
            apply_short_form(&mut j, c);
            j
        })
        .collect()
}

/// Queue a reviewed video from the repository through the normal posting claims.
pub async fn queue_campaign(folder: &std::path::Path) -> Result<String, String> {
    campaign(folder, false).await
}
pub async fn validate_youtube_campaign(folder: &std::path::Path) -> Result<String, String> {
    campaign(folder, true).await
}
async fn campaign(folder: &std::path::Path, validate_only: bool) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Campaign {
        id: String, shop: String, title: String, description: String,
        target_path: String, hashtags: Vec<String>, platforms: Vec<Platform>,
        publish_at_utc: Option<String>,
    }
    let manifest = std::fs::read(folder.join("campaign.json")).map_err(|e| e.to_string())?;
    let c: Campaign = serde_json::from_slice(&manifest).map_err(|e| e.to_string())?;
    if c.id.is_empty() || !c.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || c.shop != "beauty" || c.platforms.is_empty() || !c.target_path.starts_with("/products/") {
        return Err("Invalid buying campaign manifest".into());
    }
    let dedicated = c.id.starts_with("reviewed-yt-v2-");
    if dedicated && (c.id.len() > 90 || c.id.len() <= "reviewed-yt-v2-".len() || !c.id.bytes().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')) {
        return Err("Dedicated campaign ID must be reviewed-yt-v2- plus a lowercase slug".into());
    }
    let reviewed_video = if dedicated {
        if folder.file_name().and_then(|n| n.to_str()) != Some(c.id.as_str()) { return Err("Campaign folder must match stable ID".into()); }
        if c.platforms != vec![Platform::YouTube] { return Err("Dedicated campaign must target only YouTube".into()); }
        Some(crate::beauty_yt::validate(folder, &c.title, &c.description)?)
    } else { None };
    if validate_only {
        if !dedicated { return Err("Expected a reviewed-yt-v2- YouTube campaign".into()); }
        let when = crate::beauty_yt::publish_at(c.publish_at_utc.as_deref(), chrono::Utc::now())?;
        return Ok(format!("Validated {} for {} locally (reuse history checked only when queueing); nothing queued or posted",c.id,when));
    }
    if dedicated && !crate::beauty_yt::owner() {
        return Err("Beauty YouTube must be queued by its selected uploader".into());
    }
    // Serialize enqueue on the selected computer; GitHub also serializes by workflow group.
    // A crash can leave this lock behind; don't guess that an old lock is safe to remove.
    let _footage_lock = if dedicated {
        Some(crate::beauty_yt::FootageLock::acquire()?)
    } else { None };
    let store = b2()?;
    let client = crate::runtime::http_client();
    let suffix = format!("/{}.json", c.id);
    let namespace = if dedicated { "reviewed-youtube" } else { "schedule" };
    if b2_list_checked(&client, &store, &format!("{namespace}/{}/", c.shop)).await?.iter().any(|key| key.ends_with(&suffix)) {
        return Ok(format!("Campaign {} already has a schedule", c.id));
    }
    let now = chrono::Utc::now();
    let when = if dedicated { crate::beauty_yt::publish_at(c.publish_at_utc.as_deref(), now)? } else { now };
    let mut jobs = Vec::new();
    for platform in c.platforms {
        if crate::beauty_yt::scoped(&c.shop, &platform) && !dedicated { continue; }
        let key = platform_key(&platform);
        let mut job = PublishJob::new(&c.id, &c.shop, platform, &c.title, &c.description, c.hashtags.clone(), &when.to_rfc3339());
        job.reviewed_campaign = true;
        job.id = format!("{}-{}", c.id, key);
        job.status = "scheduled".into();
        job.target_path = c.target_path.clone();
        jobs.push(job);
    }
    if jobs.is_empty() { return Err("No eligible platforms for legacy campaign".into()); }
    let video = match reviewed_video {
        Some(verified) => {
            reserve_youtube_footage(&client, &store, &c.id, &verified.claims).await?;
            verified.video
        }
        None => std::fs::read(folder.join("video.mp4")).map_err(|e| e.to_string())?,
    };
    b2_put_bytes(&client, &store, video, &format!("videos/{}.mp4", c.id), "video/mp4").await?;
    let path = format!("{namespace}/{}/{}/{}.json",c.shop,when.format("%Y-%m-%d"),c.id);
    b2_put_bytes(&client, &store, serde_json::to_vec(&jobs).map_err(|e| e.to_string())?, &path, "application/json").await?;
    Ok(format!("Queued {} reviewed posts at {}", jobs.len(), path))
}

// Write one immutable receipt before storing video bytes or publishing a schedule.
async fn reserve_youtube_footage(client: &reqwest::Client, store: &B2, id: &str, proposed: &crate::beauty_yt::FootageClaims) -> Result<(), String> {
    let prefix = "reviewed-yt-footage/beauty/";
    let ours = format!("{prefix}{id}.json");
    let mut found_same = false;
    for key in crate::hosting::list_youtube_footage_history(client, store, prefix).await? {
        let previous: crate::beauty_yt::FootageClaims = serde_json::from_slice(&b2_get(client, store, &key).await?)
            .map_err(|_| "Skin Care footage history is unreadable; queue unchanged")?;
        if previous.assets.is_empty() || previous.hashes.is_empty() {
            return Err("Skin Care footage history is incomplete; queue unchanged".into());
        }
        if key == ours {
            if &previous != proposed {
                return Err("This campaign already reserved different footage; review before retrying".into());
            }
            found_same = true;
        } else if proposed.conflicts(&previous) {
            return Err("Previously reserved Skin Care footage or export; use a fresh capture".into());
        }
    }
    if !found_same {
        b2_put_bytes(client, store, serde_json::to_vec(proposed).map_err(|e| e.to_string())?, &ours, "application/json").await?;
    }
    Ok(())
}

/// Called by render-packs after a video is uploaded.
pub async fn schedule_video(client: &reqwest::Client, b2: &B2, c: &VideoConcept, video_id: &str) -> Result<usize, String> {
    let now = chrono::Utc::now();
    let day = now.format("%Y-%m-%d").to_string();
    let prefix = format!("schedule/{}/{}/", c.shop, day);
    let slot = b2_list(client, b2, &prefix).await?.len() as u32;
    let mut jobs = plan_posts(c, video_id, slot, now);
    // Test switch: post as soon as possible instead of at the evening slot.
    if std::env::var("SCHEDULE_NOW").map(|v| v == "1").unwrap_or(false) {
        for j in jobs.iter_mut() {
            j.scheduled_time_utc = now.to_rfc3339();
        }
    }
    let bytes = serde_json::to_vec_pretty(&jobs).map_err(|e| e.to_string())?;
    b2_put_bytes(client, b2, bytes, &schedule_key(&c.shop, &day, video_id), "application/json").await?;
    Ok(jobs.len())
}

/// Minutes after the loop's start time for each platform, so one video does not
/// hit every network in the same minute.
pub fn platform_stagger(p: &Platform) -> i64 {
    match platform_key(p) {
        "instagram" => 0,
        "facebook" => 5,
        "youtube" => 10,
        "tiktok" => 15,
        "pinterest" => 20,
        "bluesky" => 25,
        "threads" => 30,
        "telegram" => 35,
        "mastodon" => 40,
        "pixelfed" => 45,
        "tumblr" => 50,
        "dailymotion" => 55,
        _ => 30,
    }
}

/// Facebook's afternoon post (loop "a", 16:xx UTC = late morning in the US) got the fewest
/// views (Dec 2026: 0-27 vs 118-185 for the 23:xx post). Move it to US evening:
/// +9 h puts it at about 01:05 UTC (8 pm US Eastern). The 01:10 UTC autopilot run posts it.
pub fn facebook_evening_delay(p: &Platform, base: chrono::DateTime<chrono::Utc>) -> i64 {
    use chrono::Timelike;
    if platform_key(p) == "facebook" && (12..=20).contains(&base.hour()) { 9 * 60 } else { 0 }
}

/// PublishJobs for a video posted in a fixed loop starting at `base` (UTC).
pub fn plan_posts_at(c: &VideoConcept, video_id: &str, base: chrono::DateTime<chrono::Utc>) -> Vec<PublishJob> {
    CLOUD_PLATFORMS
        .iter()
        .filter(|p| !crate::beauty_yt::scoped(&c.shop, p))
        .map(|p| {
            let when = base + chrono::Duration::minutes(platform_stagger(p) + facebook_evening_delay(p, base));
            let mut j = PublishJob::new(video_id, &c.shop, p.clone(), &c.title, &c.description, c.hashtags.clone(), &when.to_rfc3339());
            j.status = "scheduled".into();
            j.target_path = c.target_path.clone();
            j.hook = c.hook.clone();
            j.comment_question = c.comment_question.clone();
            j.keywords = c.keywords.clone();
            apply_short_form(&mut j, c);
            j
        })
        .collect()
}

/// Instagram / TikTok jobs of a concept that has a rendered short-form version use that
/// version's own video, hook, caption, hashtags and ask. Every other job stays as it is.
fn apply_short_form(j: &mut PublishJob, c: &VideoConcept) {
    let key = platform_key(&j.platform);
    if key != "instagram" && key != "tiktok" {
        return;
    }
    let Some(sf) = c.short_for(key) else { return };
    j.video_key = sf.video_key.clone();
    j.hook = if sf.caption_first_line.trim().is_empty() { sf.hook.clone() } else { sf.caption_first_line.clone() };
    j.description = sf.caption.clone();
    j.hashtags = sf.hashtags.clone();
    j.comment_question = sf.ask.clone();
    j.comment_reply = sf.comment_reply.clone();
    j.short_format = sf.format.clone();
    j.short_pattern = sf.hook_pattern.clone();
    if key == "tiktok" {
        j.post_notes = crate::shortform::check::tiktok_checklist(sf);
    }
}

/// Write the schedule for a video of a fixed loop (see slots.rs). The day folder is
/// the UTC day of `base`, so post-due finds it.
pub async fn schedule_at(client: &reqwest::Client, b2: &B2, c: &VideoConcept, video_id: &str, base: chrono::DateTime<chrono::Utc>) -> Result<usize, String> {
    let mut jobs = plan_posts_at(c, video_id, base);
    if std::env::var("SCHEDULE_NOW").map(|v| v == "1").unwrap_or(false) {
        let now = chrono::Utc::now().to_rfc3339();
        for j in jobs.iter_mut() {
            j.scheduled_time_utc = now.clone();
        }
    }
    let day = base.format("%Y-%m-%d").to_string();
    let bytes = serde_json::to_vec_pretty(&jobs).map_err(|e| e.to_string())?;
    b2_put_bytes(client, b2, bytes, &schedule_key(&c.shop, &day, video_id), "application/json").await?;
    Ok(jobs.len())
}

/// `DISABLED_PLATFORMS=parent:facebook,beauty:tiktok` turns a shop's platform off
/// (posts become "skipped", no alert). For platforms known to be blocked.
pub fn platform_disabled(list: &str, shop: &str, platform: &str) -> bool {
    list.split(',')
        .map(|s| s.trim().to_lowercase())
        .any(|s| s == format!("{}:{}", shop, platform) || s == format!("*:{}", platform))
}

// Only explicitly reviewed campaigns have a restricted platform list.
fn reviewed_campaign(job: &PublishJob) -> bool {
    job.reviewed_campaign
}

/// Jobs for cloud platforms a schedule does not have yet (for example YouTube,
/// added after older schedules were made). `due_now` posts them at `now`.
pub fn missing_jobs(jobs: &[PublishJob], slot: u32, now: chrono::DateTime<chrono::Utc>, due_now: bool) -> Vec<PublishJob> {
    let Some(base) = jobs.first() else { return Vec::new() };
    if reviewed_campaign(base) { return Vec::new(); }
    let offset = if base.shop == "parent" { 30 } else { 0 };
    CLOUD_PLATFORMS
        .iter()
        .filter(|p| !crate::beauty_yt::scoped(&base.shop, p))
        .filter(|p| !jobs.iter().any(|j| &j.platform == *p))
        .map(|p| {
            let when = if due_now { now } else { next_platform_slot(now, platform_key(p), slot, offset) };
            let mut j = PublishJob::new(&base.video_job_id, &base.shop, p.clone(), &base.title, &base.description, base.hashtags.clone(), &when.to_rfc3339());
            j.status = "scheduled".into();
            j.target_path = base.target_path.clone();
            j.hook = base.hook.clone();
            j.comment_question = base.comment_question.clone();
            j.keywords = base.keywords.clone();
            j
        })
        .collect()
}

/// Adds missing platforms to today's schedules. The video whose id is `now_video`
/// gets its new posts right away (used to test a platform once).
pub async fn add_missing_platforms(now_video: Option<&str>) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let now = chrono::Utc::now();
    let day = now.format("%Y-%m-%d").to_string();
    let mut lines = Vec::new();
    for shop in crate::models::active_shops().iter().map(|s| s.id) {
        let mut keys = b2_list(&client, &b2, &format!("schedule/{}/{}/", shop, day)).await?;
        keys.sort();
        for (slot, key) in keys.iter().enumerate() {
            let mut jobs: Vec<PublishJob> = serde_json::from_slice(&b2_get(&client, &b2, key).await?).map_err(|e| e.to_string())?;
            let due_now = jobs.first().map(|j| Some(j.video_job_id.as_str()) == now_video).unwrap_or(false);
            let extra = missing_jobs(&jobs, slot as u32, now, due_now);
            if extra.is_empty() {
                continue;
            }
            for j in &extra {
                lines.push(format!("{} {:?} '{}' at {}", shop, j.platform, j.title, j.scheduled_time_utc));
            }
            jobs.extend(extra);
            let bytes = serde_json::to_vec_pretty(&jobs).map_err(|e| e.to_string())?;
            b2_put_bytes(&client, &b2, bytes, key, "application/json").await?;
        }
    }
    Ok(lines)
}

/// Test helper: moves every not-yet-posted job in today's schedules to `start_in` minutes
/// from now, one video every `step` minutes.
pub async fn reschedule_now(start_in: i64, step: i64) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let now = chrono::Utc::now();
    let day = now.format("%Y-%m-%d").to_string();
    let posted: std::collections::BTreeSet<String> = b2_list(&client, &b2, "posted/").await?.into_iter().collect();
    let mut lines = Vec::new();
    let mut n = 0i64;
    for shop in crate::models::active_shops().iter().map(|s| s.id) {
        let mut keys = b2_list(&client, &b2, &format!("schedule/{}/{}/", shop, day)).await?;
        keys.sort();
        for key in keys {
            let mut jobs: Vec<PublishJob> = serde_json::from_slice(&b2_get(&client, &b2, &key).await?).map_err(|e| e.to_string())?;
            let when = (now + chrono::Duration::minutes(start_in + n * step)).to_rfc3339();
            let mut changed = false;
            for j in jobs.iter_mut() {
                if posted.contains(&format!("posted/{}.json", j.id)) {
                    continue;
                }
                j.scheduled_time_utc = when.clone();
                changed = true;
                lines.push(format!("{} {:?} -> {}", shop, j.platform, when));
            }
            if changed {
                n += 1;
                let bytes = serde_json::to_vec_pretty(&jobs).map_err(|e| e.to_string())?;
                b2_put_bytes(&client, &b2, bytes, &key, "application/json").await?;
            }
        }
    }
    Ok(lines)
}

/// Day part of a schedule key, if it is within the last `days` days.
fn recent_schedule(key: &str, today: chrono::NaiveDate, days: i64) -> bool {
    let parts: Vec<&str> = key.split('/').collect();
    if parts.len() != 4 || !matches!(parts[0], "schedule" | "reviewed-youtube") {
        return false;
    }
    match chrono::NaiveDate::parse_from_str(parts[2], "%Y-%m-%d") {
        Ok(d) => (today - d).num_days() <= days,
        Err(_) => false,
    }
}

/// What to do with one job right now. Pure, so it is tested.
#[derive(Debug, PartialEq)]
pub enum Decision {
    Wait,
    Skip,
    Expire,
    Stuck,
    Post,
}

pub fn decide(job: &PublishJob, rec: Option<&PostRecord>, now: chrono::DateTime<chrono::Utc>) -> Decision {
    if let Some(r) = rec {
        if r.is_final() {
            return Decision::Skip;
        }
        if r.status == "posting" {
            // An unreadable time must not hide a stuck claim forever: treat it as old (then it is
            // marked check-by-hand, never re-posted).
            let at = chrono::DateTime::parse_from_rfc3339(&r.updated_at)
                .map(|t| t.with_timezone(&chrono::Utc))
                .unwrap_or(now - chrono::Duration::minutes(CLAIM_MINUTES));
            return if (now - at).num_minutes() >= CLAIM_MINUTES { Decision::Stuck } else { Decision::Skip };
        }
        if r.tries >= MAX_TRIES {
            return Decision::Expire;
        }
    }
    let Ok(when) = chrono::DateTime::parse_from_rfc3339(&job.scheduled_time_utc) else { return Decision::Skip };
    let when = when.with_timezone(&chrono::Utc);
    if now < when {
        return Decision::Wait;
    }
    if (now - when).num_hours() >= MAX_LATE_HOURS {
        return Decision::Expire;
    }
    Decision::Post
}

async fn save(client: &reqwest::Client, b2: &B2, r: &PostRecord) -> Result<(), String> {
    if !std::env::var("PUBLISH_MODE").map(|m| m.eq_ignore_ascii_case("live")).unwrap_or(false) {
        return Ok(()); // a dry run never changes B2
    }
    let bytes = serde_json::to_vec_pretty(r).map_err(|e| e.to_string())?;
    b2_put_bytes(client, b2, bytes, &format!("posted/{}.json", r.job_id), "application/json").await
}

/// Platforms the laptop posts (`post-extras`). Since 3 Dec 2026 GitHub `post-due` also posts
/// the ones named in env CLOUD_EXTRAS (e.g. "telegram,mastodon"), with the
/// SAME job ids, so whichever runs first posts and the other sees the posted/ record and skips.
pub const LOCAL_PLATFORMS: [&str; 5] = ["telegram", "mastodon", "pixelfed", "tumblr", "dailymotion"];

fn is_local(p: &Platform) -> bool {
    LOCAL_PLATFORMS.contains(&platform_key(p))
}

/// Env names a laptop platform needs for one shop (same as more_platforms.rs reads).
fn extra_key_names(p: &Platform, shop: &str) -> Vec<String> {
    let s = shop.to_uppercase();
    match platform_key(p) {
        "telegram" => vec!["TELEGRAM_POSTER_BOT_TOKEN".into(), format!("TELEGRAM_CHANNEL_{s}")],
        "mastodon" => vec![format!("MASTODON_INSTANCE_{s}"), format!("MASTODON_TOKEN_{s}")],
        "pixelfed" => vec![format!("PIXELFED_INSTANCE_{s}"), format!("PIXELFED_TOKEN_{s}")],
        "tumblr" => ["TUMBLR_BLOG", "TUMBLR_CONSUMER_KEY", "TUMBLR_CONSUMER_SECRET", "TUMBLR_TOKEN", "TUMBLR_TOKEN_SECRET"].iter().map(|k| format!("{k}_{s}")).collect(),
        "dailymotion" => vec![format!("DAILYMOTION_API_KEY_{s}"), format!("DAILYMOTION_API_SECRET_{s}"), format!("DAILYMOTION_USERNAME_{s}")],
        _ => Vec::new(),
    }
}

/// GitHub only takes a laptop platform when its keys are really there: a "not set" answer
/// would be saved as "skipped" and stop the laptop from posting it.
fn extra_keys_set(p: &Platform, shop: &str) -> bool {
    let names = extra_key_names(p, shop);
    !names.is_empty() && names.iter().all(|n| std::env::var(n).map(|v| !v.trim().is_empty()).unwrap_or(false))
}

/// Pure helper (tested): laptop platforms GitHub may post too (env CLOUD_EXTRAS).
pub fn cloud_extra(list: &str, p: &Platform) -> bool {
    is_local(p) && list.split(',').any(|x| x.trim().eq_ignore_ascii_case(platform_key(p)))
}

/// The laptop's jobs for one video: the schedule's own jobs for local platforms, plus
/// made-up ones (fixed id, so never posted twice) for platforms the schedule lacks.
pub fn local_jobs(jobs: &[PublishJob]) -> Vec<PublishJob> {
    let Some(base) = jobs.iter().find(|j| j.platform == Platform::Instagram).or(jobs.first()) else { return Vec::new() };
    if reviewed_campaign(base) {
        return jobs.iter().filter(|job| is_local(&job.platform)).cloned().collect();
    }
    let base_time = chrono::DateTime::parse_from_rfc3339(&base.scheduled_time_utc).ok();
    CLOUD_PLATFORMS
        .iter()
        .filter(|p| is_local(p))
        .filter_map(|p| {
            if let Some(j) = jobs.iter().find(|j| &j.platform == p) {
                return Some(j.clone());
            }
            let t = base_time? + chrono::Duration::minutes(platform_stagger(p) - platform_stagger(&base.platform));
            let mut j = base.clone();
            j.platform = p.clone();
            j.id = format!("{}-{}", base.video_job_id, platform_key(p));
            j.scheduled_time_utc = t.with_timezone(&chrono::Utc).to_rfc3339();
            j.status = "scheduled".into();
            Some(j)
        })
        .collect()
}

/// (video id, shop, platform) already posted by hand with tools-local/backfill.py.
fn backfilled() -> std::collections::BTreeSet<(String, String, String)> {
    let Ok(path) = std::env::var("BACKFILL_LOG") else { return Default::default() };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.to_string(), w.next()?.to_string(), w.next()?.to_string()))
        })
        .collect()
}

/// GitHub: post everything that is due; laptop platforms only when named in CLOUD_EXTRAS.
pub async fn post_due() -> Result<Vec<String>, String> {
    post_due_mode(false, false).await
}

/// Laptop: post due videos to Telegram, Mastodon, Pixelfed, Tumblr, Dailymotion
/// (a backup for the ones GitHub now posts too).
/// TikTok has no free posting API for us yet (review pending), so the cloud skips TikTok
/// jobs. This saves each recent video + its ready TikTok caption into `out_dir`
/// (`<date>_<slug>.mp4` / `.txt`) for upload in Metricool or the TikTok app. Files already
/// there are skipped, so it is safe to run every day.
pub async fn tiktok_batch(shop: &str, days: i64, out_dir: &std::path::Path) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let today = chrono::Utc::now().date_naive();
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for key in b2_list(&client, &b2, &format!("schedule/{shop}/")).await? {
        if !recent_schedule(&key, today, days) {
            continue;
        }
        let date = key.split('/').nth(2).unwrap_or("").to_string();
        let jobs: Vec<PublishJob> = match b2_get(&client, &b2, &key).await.and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
            Ok(j) => j,
            Err(e) => { lines.push(format!("{key}: could not read ({e})")); continue; }
        };
        let Some(job) = jobs.iter().find(|j| j.platform == Platform::TikTok).or_else(|| jobs.first()) else { continue };
        if !seen.insert(crate::models::job_video_key(job)) {
            continue;
        }
        let name = format!("{}_{}", date, tiktok_slug(&job.title));
        let mp4 = out_dir.join(format!("{name}.mp4"));
        if mp4.is_file() {
            continue;
        }
        let mut tt = job.clone();
        tt.platform = Platform::TikTok;
        let caption = tiktok_txt(&tt);
        match b2_get(&client, &b2, &crate::models::job_video_key(job)).await {
            Ok(bytes) => {
                std::fs::write(&mp4, bytes).map_err(|e| e.to_string())?;
                std::fs::write(out_dir.join(format!("{name}.txt")), caption).map_err(|e| e.to_string())?;
                lines.push(format!("saved {name}"));
            }
            Err(e) => lines.push(format!("{name}: video not found ({e})")),
        }
    }
    Ok(lines)
}

/// Temp file name for a downloaded video: unchanged for the shared video, per video key
/// for an Instagram/TikTok short version.
fn temp_video_name(prefix: &str, job: &PublishJob) -> String {
    if job.video_key.trim().is_empty() {
        format!("{}-{}.mp4", prefix, job.video_job_id)
    } else {
        let key = crate::models::job_video_key(job);
        let k: String = key.trim_end_matches(".mp4").chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        format!("{}-{}-{}.mp4", prefix, job.video_job_id, k)
    }
}

/// Text file saved next to a TikTok video: the caption, then (short-form versions only)
/// the pinned comment reply and the checklist to run before posting.
pub fn tiktok_txt(job: &PublishJob) -> String {
    let mut txt = caption_for(job, "tiktok");
    if !job.comment_reply.trim().is_empty() {
        txt.push_str(&format!("\n\n--- Pinned comment reply ---\n{}", job.comment_reply));
    }
    if !job.post_notes.is_empty() {
        txt.push_str("\n\n--- Before you post ---\n");
        txt.push_str(&job.post_notes.join("\n"));
    }
    txt
}

/// File-name slug: lowercase letters/digits joined by '-', at most 50 characters.
pub fn tiktok_slug(title: &str) -> String {
    let mut out = String::new();
    for ch in title.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(50).collect::<String>().trim_end_matches('-').to_string()
}

/// Owner-asked catch-up: post again the jobs of one shop + platform from the last `days` days
/// whose record says "failed" (nothing was published for them). Never touches a job that is
/// posted, posting, check-by-hand or still waiting. Lateness is ignored on purpose.
pub async fn repost_failed(shop: &str, platform: &str, days: i64) -> Result<Vec<String>, String> {
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let today = chrono::Utc::now().date_naive();
    let posted: std::collections::BTreeSet<String> = b2_list_checked(&client, &b2, "posted/").await?.into_iter().collect();
    let mut lines = Vec::new();
    let mut handled: std::collections::HashSet<String> = std::collections::HashSet::new();
    let prefix = if shop == "beauty" && platform == "youtube" { "reviewed-youtube" } else { "schedule" };
    let mut keys = b2_list(&client, &b2, &format!("{prefix}/{shop}/")).await?;
    keys.sort();
    for key in keys {
        if !recent_schedule(&key, today, days) {
            continue;
        }
        let jobs: Vec<PublishJob> = serde_json::from_slice(&b2_get(&client, &b2, &key).await?).map_err(|e| e.to_string())?;
        for job in jobs {
            if !crate::beauty_yt::permitted(&job) { continue; }
            if platform_key(&job.platform) != platform || job.shop != shop || !handled.insert(job.id.clone()) {
                continue;
            }
            let rec_key = format!("posted/{}.json", job.id);
            if !posted.contains(&rec_key) {
                continue;
            }
            let mut r: PostRecord = serde_json::from_slice(&b2_get(&client, &b2, &rec_key).await?).map_err(|e| e.to_string())?;
            if r.status != "failed" {
                continue;
            }
            // Claim first, so a crash can never lead to a double post.
            r.status = "posting".into();
            r.tries += 1;
            r.updated_at = chrono::Utc::now().to_rfc3339();
            save(&client, &b2, &r).await?;
            let video_key = crate::models::job_video_key(&job);
            let path = std::env::temp_dir().join(temp_video_name("sma-repost", &job));
            let outcome = match b2_get(&client, &b2, &video_key).await.and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
                Err(e) => Outcome::Failed(format!("video download failed: {e}")),
                Ok(()) => {
                    let url = b2_signed_link_for(&client, &b2, &video_key, 6 * 3600).await.ok();
                    let caption = caption_for(&job, platform);
                    let link = link_for(&job, platform);
                    crate::platforms::post(&client, platform, &job, &path, &caption, &link, url.as_deref()).await
                }
            };
            let _ = std::fs::remove_file(&path);
            let (status, note, id) = match outcome {
                Outcome::Posted(id) => ("posted", String::new(), id),
                Outcome::NotConfigured(m) => ("skipped", m, String::new()),
                Outcome::Retry(m) => ("retry", m, String::new()),
                Outcome::Failed(m) => ("failed", m, String::new()),
                Outcome::CheckByHand(m) => ("check-by-hand", m, String::new()),
            };
            r.status = status.into();
            r.note = note.clone();
            r.post_id = id.clone();
            r.updated_at = chrono::Utc::now().to_rfc3339();
            save(&client, &b2, &r).await?;
            lines.push(format!("{status} {shop} {platform} '{}' {id}{note}", job.title));
        }
    }
    Ok(lines)
}

pub async fn post_extras() -> Result<Vec<String>, String> {
    post_due_mode(true, false).await
}

pub async fn post_beauty_youtube() -> Result<Vec<String>, String> {
    if !crate::beauty_yt::owner() { return Err("Beauty YouTube uploader is not owned by this runner".into()); }
    post_due_mode(false, true).await
}
async fn post_due_mode(local: bool, youtube_only: bool) -> Result<Vec<String>, String> {
    let done_by_hand = if local { backfilled() } else { Default::default() };
    let b2 = b2()?;
    let client = crate::runtime::http_client();
    let dry = !std::env::var("PUBLISH_MODE").map(|m| m.eq_ignore_ascii_case("live")).unwrap_or(false);
    let disabled = std::env::var("DISABLED_PLATFORMS").unwrap_or_default();
    let now = chrono::Utc::now();
    let today = now.date_naive();
    // Strict listing: if one store cannot be read, stop instead of risking a double post.
    let posted: std::collections::BTreeSet<String> = b2_list_checked(&client, &b2, "posted/").await?.into_iter().collect();
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    // Job ids already handled in this run (a job listed twice must never be sent twice).
    let mut handled: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut keys = if youtube_only { Vec::new() } else { b2_list(&client, &b2, "schedule/").await? };
    if !local && crate::beauty_yt::owner() { match b2_list_checked(&client,&b2,"reviewed-youtube/beauty/").await { Ok(new) => keys.extend(new), Err(e) if youtube_only => return Err(format!("Beauty YouTube queue unavailable: {e}")), Err(e) => problems.push(format!("Beauty YouTube queue unavailable: {e}")), } }
    for key in keys {
        if !recent_schedule(&key, today, 2) {
            continue;
        }
        let jobs: Vec<PublishJob> = match b2_get(&client, &b2, &key).await.and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
            Ok(j) => j,
            Err(e) => {
                problems.push(format!("{}: {}", key, e));
                continue;
            }
        };
        let jobs: Vec<PublishJob> = if youtube_only || key.starts_with("reviewed-youtube/") {
            jobs.into_iter().filter(|j| crate::beauty_yt::scoped(&j.shop, &j.platform)).collect()
        } else if local {
            local_jobs(&jobs)
        } else {
            let extras = std::env::var("CLOUD_EXTRAS").unwrap_or_default();
            let mut v: Vec<PublishJob> = local_jobs(&jobs).into_iter().filter(|j| cloud_extra(&extras, &j.platform) && extra_keys_set(&j.platform, &j.shop)).collect();
            let mut own: Vec<PublishJob> = jobs.into_iter().filter(|j| !is_local(&j.platform)).collect();
            own.append(&mut v);
            own
        };
        let mut video: Option<(String, std::path::PathBuf)> = None;
        for job in jobs {
            if !crate::beauty_yt::permitted(&job) { continue; }
            if done_by_hand.contains(&(job.video_job_id.clone(), job.shop.clone(), platform_key(&job.platform).to_string())) {
                continue;
            }
            if !handled.insert(job.id.clone()) {
                continue;
            }
            let rec_key = format!("posted/{}.json", job.id);
            let rec: Option<PostRecord> = if posted.contains(&rec_key) {
                // The record exists. If it cannot be read or understood, do NOT treat the job as
                // "never posted" (that would post it again): skip it and report.
                match b2_get(&client, &b2, &rec_key).await.and_then(|b| serde_json::from_slice::<PostRecord>(&b).map_err(|e| e.to_string())) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        problems.push(format!("{} {} '{}': post record {} unreadable, skipped to avoid a double post ({})", job.shop, platform_key(&job.platform), job.title, rec_key, e));
                        continue;
                    }
                }
            } else {
                None
            };
            let platform = platform_key(&job.platform).to_string();
            let mut r = rec.clone().unwrap_or(PostRecord {
                job_id: job.id.clone(),
                video_id: job.video_job_id.clone(),
                shop: job.shop.clone(),
                platform: platform.clone(),
                ..Default::default()
            });
            r.updated_at = now.to_rfc3339();
            match decide(&job, rec.as_ref(), now) {
                Decision::Wait | Decision::Skip => continue,
                // Laptop platform, old video, never tried: ignore quietly (no alert, no record).
                Decision::Expire if is_local(&job.platform) && rec.is_none() => continue,
                Decision::Expire => {
                    r.status = "expired".into();
                    r.note = format!("not posted within {} h", MAX_LATE_HOURS);
                    save(&client, &b2, &r).await?;
                    lines.push(format!("expired {} {} '{}'", job.shop, platform, job.title));
                    problems.push(format!("{} {} '{}' was NOT posted (more than {} h late or {} failed tries)", job.shop, platform, job.title, MAX_LATE_HOURS, MAX_TRIES));
                    continue;
                }
                Decision::Stuck => {
                    r.status = "check-by-hand".into();
                    r.note = "a run stopped while posting; check the platform before re-posting".into();
                    save(&client, &b2, &r).await?;
                    problems.push(format!("{} {} '{}' may or may not be posted", job.shop, platform, job.title));
                    continue;
                }
                Decision::Post => {}
            }

            let key = platform.as_str();
            let shop_off = !crate::models::shop_active(&job.shop);
            if shop_off || platform_disabled(&disabled, &job.shop, key) {
                r.status = "skipped".into();
                r.note = if shop_off { "shop turned off (SMA_SHOPS)".into() } else { "turned off with DISABLED_PLATFORMS".into() };
                save(&client, &b2, &r).await?;
                continue;
            }

            // Claim first, so a crash can never lead to a double post.
            r.status = "posting".into();
            r.tries += 1;
            save(&client, &b2, &r).await?;

            let video_key = crate::models::job_video_key(&job);
            let outcome = if dry {
                Outcome::Posted(format!("dry-{}", job.id.chars().take(8).collect::<String>()))
            } else {
                // One downloaded file per video key: an Instagram/TikTok short version and
                // the shared video of the same schedule file must never be mixed up.
                if video.as_ref().map(|(k, _)| k != &video_key).unwrap_or(false) {
                    if let Some((_, old)) = video.take() {
                        let _ = std::fs::remove_file(old);
                    }
                }
                if video.is_none() {
                    let path = std::env::temp_dir().join(temp_video_name("sma-post", &job));
                    match b2_get(&client, &b2, &video_key).await.and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
                        Ok(()) => video = Some((video_key.clone(), path)),
                        Err(e) => {
                            r.status = "retry".into();
                            r.note = format!("video download failed: {}", e);
                            save(&client, &b2, &r).await?;
                            problems.push(r.note.clone());
                            continue;
                        }
                    }
                }
                let url = b2_signed_link_for(&client, &b2, &video_key, 6 * 3600).await.ok();
                let caption = caption_for(&job, &platform);
                let link = link_for(&job, &platform);
                crate::platforms::post(&client, &platform, &job, video.as_ref().map(|(_, p)| p.as_path()).unwrap(), &caption, &link, url.as_deref()).await
            };
            let (status, note, id) = match outcome {
                Outcome::Posted(id) => (if dry { "dry" } else { "posted" }, String::new(), id),
                Outcome::NotConfigured(m) => ("skipped", m, String::new()),
                Outcome::Retry(m) => ("retry", m, String::new()),
                Outcome::Failed(m) => ("failed", m, String::new()),
                Outcome::CheckByHand(m) => ("check-by-hand", m, String::new()),
            };
            r.status = status.into();
            r.note = note.clone();
            r.post_id = id;
            r.updated_at = chrono::Utc::now().to_rfc3339();
            save(&client, &b2, &r).await?;
            lines.push(format!("{} {} {} '{}' {}", status, job.shop, platform, job.title, note));
            if matches!(status, "failed" | "check-by-hand") {
                problems.push(format!("{} {}: {}", job.shop, platform, note));
            }
        }
        if let Some((_, p)) = video {
            let _ = std::fs::remove_file(p);
        }
    }
    if !problems.is_empty() {
        crate::logger::error(&format!("post-due problems: {}", problems.join("; ")));
        lines.push(format!("PROBLEMS: {}", problems.join("; ")));
        // Each problem is reported once: it is only listed in the run where the post
        // changed to failed / expired / check-by-hand.
        crate::telegram::alert(&client, &format!("Posting problem(s):\n- {}", problems.join("\n- "))).await;
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job_at(t: &str) -> PublishJob {
        PublishJob::new("v", "beauty", Platform::Facebook, "T", "D", vec![], t)
    }
    fn rec(status: &str, tries: u32, at: &str) -> PostRecord {
        PostRecord { status: status.into(), tries, updated_at: at.into(), ..Default::default() }
    }

    #[test]
    fn decides_when_to_post() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-25T12:00:00Z").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(decide(&job_at("2026-11-25T13:00:00Z"), None, now), Decision::Wait);
        assert_eq!(decide(&job_at("2026-11-25T11:50:00Z"), None, now), Decision::Post);
        assert_eq!(decide(&job_at("2026-11-25T04:00:00Z"), None, now), Decision::Expire);
        let due = job_at("2026-11-25T11:50:00Z");
        assert_eq!(decide(&due, Some(&rec("posted", 1, "")), now), Decision::Skip);
        assert_eq!(tiktok_slug("Before You Buy: SampleBrand Serum!"), "before-you-buy-samplebrand-serum");
        assert_eq!(decide(&due, Some(&rec("failed", 1, "")), now), Decision::Skip);
        assert_eq!(decide(&due, Some(&rec("posting", 1, "2026-11-25T11:55:00Z")), now), Decision::Skip);
        assert_eq!(decide(&due, Some(&rec("posting", 1, "2026-11-25T11:00:00Z")), now), Decision::Stuck);
        // an unreadable time on a claim is treated as old: marked check-by-hand, never re-posted
        assert_eq!(decide(&due, Some(&rec("posting", 1, "garbage")), now), Decision::Stuck);
        assert_eq!(decide(&due, Some(&rec("posting", 1, "")), now), Decision::Stuck);
        assert_eq!(decide(&due, Some(&rec("retry", 1, "")), now), Decision::Post);
        assert_eq!(decide(&due, Some(&rec("retry", MAX_TRIES, "")), now), Decision::Expire);
    }

    #[test]
    fn only_recent_schedule_files() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        assert!(recent_schedule("schedule/beauty/2026-11-24/x.json", today, 2));
        assert!(!recent_schedule("schedule/beauty/2026-11-20/x.json", today, 2));
        assert!(!recent_schedule("schedule/beauty/x.json", today, 2));
    }

    #[test]
    fn laptop_jobs_have_fixed_ids_and_times() {
        let mut ig = job_at("2026-12-01T06:00:00+00:00");
        ig.platform = Platform::Instagram;
        let mut fb = ig.clone();
        fb.platform = Platform::Facebook;
        let a = local_jobs(&[fb.clone(), ig.clone()]);
        let b = local_jobs(&[fb, ig.clone()]);
        assert_eq!(a.len(), LOCAL_PLATFORMS.len());
        assert_eq!(a.iter().map(|j| j.id.clone()).collect::<Vec<_>>(), b.iter().map(|j| j.id.clone()).collect::<Vec<_>>());
        let tg = a.iter().find(|j| j.platform == Platform::Telegram).unwrap();
        assert_eq!(tg.id, format!("{}-telegram", ig.video_job_id));
        assert!(tg.scheduled_time_utc.starts_with("2026-12-01T06:35:00"));
    }

    #[test]
    fn one_post_per_cloud_platform() {
        let c = VideoConcept { shop: "beauty".into(), title: "T".into(), ..Default::default() };
        let now = chrono::Utc::now();
        let jobs = plan_posts(&c, "vid", 0, now);
        assert_eq!(jobs.len(), CLOUD_PLATFORMS.len()-1);
        assert!(jobs.iter().all(|j| j.platform != Platform::YouTube));
        assert!(missing_jobs(&jobs, 0, now, true).is_empty());
        assert!(jobs.iter().all(|j| j.video_job_id == "vid" && j.status == "scheduled"));
    }

    #[test]
    fn adds_only_missing_platforms() {
        let c = VideoConcept { shop: "parent".into(), title: "T".into(), ..Default::default() };
        let now = chrono::Utc::now();
        let mut jobs = plan_posts(&c, "vid", 0, now);
        jobs.retain(|j| j.platform != Platform::YouTube);
        let extra = missing_jobs(&jobs, 0, now, true);
        assert_eq!(extra.len(), 1);
        assert_eq!(extra[0].platform, Platform::YouTube);
        assert_eq!(extra[0].video_job_id, "vid");
        assert_eq!(extra[0].scheduled_time_utc, now.to_rfc3339());
        jobs.extend(extra);
        assert!(missing_jobs(&jobs, 0, now, false).is_empty());
    }

    #[test]
    fn reviewed_campaigns_never_gain_unselected_platforms() {
        let now = chrono::Utc::now();
        let mut j = job_at(&now.to_rfc3339());
        j.platform = Platform::Facebook;
        j.reviewed_campaign = true;
        j.video_job_id = "reviewed-example-campaign".into();
        assert!(local_jobs(std::slice::from_ref(&j)).is_empty());
        assert!(missing_jobs(std::slice::from_ref(&j), 0, now, true).is_empty());
    }

    fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
        // id and created_at are random per job; everything else must match.
        let mut v = serde_json::to_value(v).unwrap();
        let items: Vec<&mut serde_json::Value> = match &mut v {
            serde_json::Value::Array(a) => a.iter_mut().collect(),
            other => vec![other],
        };
        for it in items {
            if let Some(o) = it.as_object_mut() {
                o.remove("id");
                o.remove("created_at");
            }
        }
        v
    }

    fn short_concept() -> VideoConcept {
        let sf = |platform: &str| crate::models::ShortForm {
            platform: platform.into(),
            format: format!("{platform}-fmt"),
            hook_pattern: format!("{platform}-pattern"),
            hook: "Short hook".into(),
            caption_first_line: if platform == "instagram" { "Skin care: you're wasting half your sheet mask".into() } else { String::new() },
            caption: format!("{platform} caption body"),
            ask: format!("{platform} ask"),
            hashtags: vec!["#routinecheck".into(), "#kbeauty".into()],
            comment_reply: if platform == "tiktok" { "It is the rice toner".into() } else { String::new() },
            video_key: format!("videos/vid-{platform}.mp4"),
            ..Default::default()
        };
        VideoConcept {
            shop: "beauty".into(),
            title: "T".into(),
            description: "Shared description".into(),
            hashtags: vec!["#shared".into()],
            hook: "Shared hook".into(),
            comment_question: "Shared question?".into(),
            short_forms: vec![sf("instagram"), sf("tiktok")],
            ..Default::default()
        }
    }

    #[test]
    fn short_forms_change_only_instagram_and_tiktok_jobs() {
        let c = short_concept();
        let plain = VideoConcept { short_forms: Vec::new(), ..c.clone() };
        let base = chrono::Utc::now();
        let with = plan_posts_at(&c, "vid", base);
        let without = plan_posts_at(&plain, "vid", base);
        let with_slot = plan_posts(&c, "vid", 0, base);
        assert_eq!(with.len(), without.len());
        for (list, plain_list) in [(&with, &without), (&with_slot, &plan_posts(&plain, "vid", 0, base))] {
            for (a, b) in list.iter().zip(plain_list.iter()) {
                let key = platform_key(&a.platform);
                if key == "instagram" || key == "tiktok" {
                    assert_eq!(a.video_key, format!("videos/vid-{key}.mp4"));
                    assert_eq!(crate::models::job_video_key(a), format!("videos/vid-{key}.mp4"));
                    assert_eq!(a.description, format!("{key} caption body"));
                    assert_eq!(a.comment_question, format!("{key} ask"));
                    assert_eq!(a.hashtags, vec!["#routinecheck".to_string(), "#kbeauty".to_string()]);
                    assert_eq!(a.short_format, format!("{key}-fmt"));
                    assert_eq!(a.short_pattern, format!("{key}-pattern"));
                } else {
                    assert_eq!(json(a), json(b), "{key} job changed");
                    assert!(a.video_key.is_empty());
                    assert_eq!(a.description, "Shared description");
                    assert_eq!(a.hook, "Shared hook");
                    assert_eq!(crate::models::job_video_key(a), "videos/vid.mp4");
                }
            }
        }
        let ig = with.iter().find(|j| j.platform == Platform::Instagram).unwrap();
        assert_eq!(ig.hook, "Skin care: you're wasting half your sheet mask");
        let tt = with.iter().find(|j| j.platform == Platform::TikTok).unwrap();
        assert_eq!(tt.hook, "Short hook"); // empty caption_first_line falls back to the hook
        assert_eq!(tt.comment_reply, "It is the rice toner");
    }

    #[test]
    fn instagram_and_tiktok_without_a_rendered_short_form_stay_the_same() {
        let mut c = short_concept();
        for s in c.short_forms.iter_mut() {
            s.video_key.clear(); // not rendered: short_for gives None
        }
        let plain = VideoConcept { short_forms: Vec::new(), ..c.clone() };
        let base = chrono::Utc::now();
        assert_eq!(json(&plan_posts_at(&c, "vid", base)), json(&plan_posts_at(&plain, "vid", base)));
        assert_eq!(json(&plan_posts(&c, "vid", 1, base)), json(&plan_posts(&plain, "vid", 1, base)));
    }

    #[test]
    fn tiktok_txt_has_pinned_reply_and_checklist_only_when_set() {
        let mut job = job_at("2026-12-01T06:00:00Z");
        job.platform = Platform::TikTok;
        job.title = "Skin care tips".into();
        job.description = "Simple routine".into();
        let plain = tiktok_txt(&job);
        assert_eq!(plain, caption_for(&job, "tiktok"));
        job.comment_reply = "It is the rice toner".into();
        job.post_notes = vec!["- Does the first second show a result?".into(), "- Name the product in a comment reply".into()];
        let txt = tiktok_txt(&job);
        assert!(txt.starts_with(&plain));
        assert!(txt.contains("\n\n--- Pinned comment reply ---\nIt is the rice toner"));
        assert!(txt.ends_with("\n\n--- Before you post ---\n- Does the first second show a result?\n- Name the product in a comment reply"));
    }

    #[test]
    fn temp_video_names_are_per_video_key() {
        let mut job = job_at("2026-12-01T06:00:00Z");
        job.video_job_id = "vid".into();
        assert_eq!(temp_video_name("sma-post", &job), "sma-post-vid.mp4");
        job.video_key = "videos/vid-tiktok.mp4".into();
        assert_eq!(temp_video_name("sma-post", &job), "sma-post-vid-videos_vid-tiktok.mp4");
    }

    #[test]
    fn cloud_extras_only_for_laptop_platforms() {
        assert!(cloud_extra("telegram, Mastodon", &Platform::Mastodon));
        assert!(!cloud_extra("telegram", &Platform::Tumblr));
        assert!(!cloud_extra("youtube", &Platform::YouTube)); // not a laptop platform
        assert!(!cloud_extra("", &Platform::Telegram));
        assert_eq!(extra_key_names(&Platform::Tumblr, "parent").len(), 5);
        assert!(extra_key_names(&Platform::Telegram, "beauty").contains(&"TELEGRAM_CHANNEL_BEAUTY".to_string()));
        assert!(!extra_keys_set(&Platform::YouTube, "beauty"));
    }
}
