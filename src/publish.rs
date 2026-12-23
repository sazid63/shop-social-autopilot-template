// ============================================================================
// publish.rs — schedule posts, then deliver them when their time comes.
//
// Delivery (old PC flow, kept off by default; the cloud posts through cloud_post.rs):
//   1. direct API with the shop's tokens (platforms.rs);
//   2. if a platform is not set up, the finished video + caption goes to YOUR
//      Telegram so you can post it by hand. Nothing is ever lost.
// (3 Dec 2026: the n8n webhook path was removed; n8n itself was retired on 1 Dec.)
//
// Fixes vs the old module: no duplicate jobs, jobs scheduled for "tomorrow" are
// still found tomorrow, each job is posted once, retries are counted.
// ============================================================================

use crate::models::{
    load_all_video_jobs, load_concepts_for_today, load_open_publish_jobs, load_publish_jobs_today,
    load_video_jobs_today, next_platform_slot, publish_count_today, save_publish_jobs, Platform,
    PublishJob, VideoConcept, POSTING_WINDOWS,
};
use crate::PipelineState;
use reqwest::Client;
use std::collections::HashMap;
use std::path::Path;

/// After this many failed tries a post is marked "failed" and left alone.
const MAX_ATTEMPTS: u32 = 5;
/// Videos must be at least this old... (no) — kept simple: post when due.
const PLATFORMS: [Platform; 12] = [
    Platform::TikTok,
    Platform::Instagram,
    Platform::Facebook,
    Platform::Pinterest,
    Platform::YouTube,
    Platform::Bluesky,
    Platform::Threads,
    Platform::Telegram,
    Platform::Mastodon,
    Platform::Pixelfed,
    Platform::Tumblr,
    Platform::Dailymotion,
];

// -----------------------------------------------------------------------------
// Config
// -----------------------------------------------------------------------------

/// "auto"/"live" (default): direct API, then Telegram.  "telegram": Telegram only.
/// "dry": pretend to post (for testing the whole pipeline safely).
/// The old PC flow (schedule/publish/cycle timers) is OFF unless ORCHESTRATOR=app, so the
/// PC can never post a second time next to the cloud.
pub fn local_posting_on() -> bool {
    std::env::var("ORCHESTRATOR").map(|v| v.trim().eq_ignore_ascii_case("app")).unwrap_or(false)
}

fn normalized_publish_mode(value: Option<&str>) -> &'static str {
    match value.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "live" => "live",
        "telegram" => "telegram",
        _ => "dry",
    }
}

fn publish_mode() -> &'static str {
    normalized_publish_mode(std::env::var("PUBLISH_MODE").ok().as_deref())
}

/// Return a preview, never a persisted publishing receipt.
fn preview_due_jobs(jobs: Vec<PublishJob>, now: chrono::DateTime<chrono::Utc>) -> Vec<PublishJob> {
    jobs.into_iter().filter(|j| {
        j.status == "scheduled" && !crate::beauty_yt::scoped(&j.shop, &j.platform) &&
        chrono::DateTime::parse_from_rfc3339(&j.scheduled_time_utc)
            .map(|t| t.with_timezone(&chrono::Utc) <= now && !is_stale(&j.scheduled_time_utc, now, MAX_LATE_HOURS))
            .unwrap_or(false)
    }).map(|mut j| {
        j.status = "dry-run".into();
        j.post_id = None;
        j.delivered_via = Some("dry-run".into());
        j
    }).collect()
}

pub fn platform_key(p: &Platform) -> &'static str {
    match p {
        Platform::TikTok => "tiktok",
        Platform::Instagram => "instagram",
        Platform::Facebook => "facebook",
        Platform::Pinterest => "pinterest",
        Platform::YouTube => "youtube",
        Platform::Bluesky => "bluesky",
        Platform::Threads => "threads",
        Platform::Telegram => "telegram",
        Platform::Mastodon => "mastodon",
        Platform::Pixelfed => "pixelfed",
        Platform::Tumblr => "tumblr",
        Platform::Dailymotion => "dailymotion",
    }
}

// -----------------------------------------------------------------------------
// State: which audience region each platform targets
// -----------------------------------------------------------------------------

pub struct PublishState {
    pub platform_regions: HashMap<String, String>,
}

impl PublishState {
    pub fn new() -> Self {
        Self { platform_regions: default_regions() }
    }
}

pub fn default_regions() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("tiktok".to_string(), "USA (EST)".to_string());
    m.insert("instagram".to_string(), "Europe (CET)".to_string());
    m.insert("facebook".to_string(), "UK (GMT)".to_string());
    m.insert("pinterest".to_string(), "USA (EST)".to_string());
    m.insert("youtube".to_string(), "UK (GMT)".to_string());
    m.insert("bluesky".to_string(), "USA (EST)".to_string());
    m
}

// -----------------------------------------------------------------------------
// Scheduling: one PublishJob per (video x platform), at the audience's evening
// -----------------------------------------------------------------------------

/// Everything today's complete videos still need, as (video, concept, platform) triples.
fn missing_posts() -> Vec<(crate::models::VideoJob, VideoConcept, Platform, u32)> {
    let videos = load_video_jobs_today().unwrap_or_default();
    let concepts = load_concepts_for_today().unwrap_or_default();
    let all_jobs: Vec<PublishJob> = crate::store::load_all("publish").unwrap_or_default();

    let mut out = Vec::new();
    for shop in crate::models::active_shops() {
        let mut shop_videos: Vec<_> = videos
            .iter()
            .filter(|v| v.shop == shop.id && v.status == "complete")
            .collect();
        shop_videos.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        for (slot, v) in shop_videos.iter().enumerate() {
            let concept = match concepts.iter().find(|c| c.id == v.concept_id) {
                Some(c) => c,
                None => continue,
            };
            for p in PLATFORMS.iter().filter(|p| !crate::beauty_yt::scoped(shop.id, p)) {
                let exists = all_jobs.iter().any(|j| j.video_job_id == v.id && j.platform == *p);
                if !exists {
                    out.push(((*v).clone(), concept.clone(), p.clone(), slot as u32));
                }
            }
        }
    }
    out
}

pub fn scheduling_needed() -> bool {
    !missing_posts().is_empty()
}

pub fn schedule_today_inner(state: &PipelineState) -> Result<Vec<PublishJob>, String> {
    let _ = state; // times no longer depend on state: each platform has its own researched slots (models::platform_slots)
    let now = chrono::Utc::now();

    let mut new_jobs: Vec<PublishJob> = Vec::new();
    for (video, concept, platform, slot) in missing_posts() {
        // The second shop posts 30 minutes later so both never post in the same minute.
        let offset = if video.shop == "parent" { 30 } else { 0 };
        let when = next_platform_slot(now, platform_key(&platform), slot, offset);
        let mut job = PublishJob::new(
            &video.id,
            &video.shop,
            platform,
            &concept.title,
            &concept.description,
            concept.hashtags.clone(),
            &when.to_rfc3339(),
        );
        job.status = "scheduled".to_string();
        job.target_path = concept.target_path.clone();
        job.hook = concept.hook.clone();
        job.comment_question = concept.comment_question.clone();
        job.keywords = concept.keywords.clone();
        new_jobs.push(job);
    }
    save_publish_jobs(&new_jobs).map_err(|e| e.to_string())?;
    if !new_jobs.is_empty() {
        crate::logger::info(&format!("publish: scheduled {} post(s)", new_jobs.len()));
    }
    Ok(new_jobs)
}

// -----------------------------------------------------------------------------
// Delivery
// -----------------------------------------------------------------------------

fn shop_site(shop_id: &str) -> &'static str {
    crate::models::ALL_SHOPS.iter().find(|s| s.id == shop_id).map(|s| s.website()).unwrap_or("https://beauty.example.invalid/")
}

/// The tracked link of one post (UTM tags say which platform and which post).
pub fn link_for(job: &PublishJob, utm_source: &str) -> String {
    crate::catalog::tracked_url(shop_site(&job.shop), &job.target_path, utm_source, &job.id)
}

fn disclosure() -> String {
    std::env::var("CAPTION_DISCLOSURE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "Affiliate links on our site may earn us a commission.".to_string())
}

fn hashtags_text(job: &PublishJob, max: usize) -> String {
    job.hashtags
        .iter()
        .map(|h| format!("#{}", h.trim().trim_start_matches('#').replace(' ', "")))
        .filter(|h| h.len() > 1)
        .take(max)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Search tags: research's real search phrases first, then the hashtags; no repeats,
/// at most `max` tags and `max_chars` characters in all (YouTube allows 500).
pub fn search_tags(job: &PublishJob, max: usize, max_chars: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut used = 0;
    for t in job.keywords.iter().chain(job.hashtags.iter()) {
        let t = t.trim().trim_start_matches('#').replace(['<', '>', ',', '"'], "");
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.len() < 2 || t.len() > 60 || out.iter().any(|o| o.eq_ignore_ascii_case(&t)) {
            continue;
        }
        if out.len() >= max || used + t.len() + 1 > max_chars {
            break;
        }
        used += t.len() + 1;
        out.push(t);
    }
    out
}

/// "Related searches: a · b" line from research's search phrases (empty if none).
fn related_line(job: &PublishJob, n: usize) -> String {
    let k: Vec<String> = job.keywords.iter().map(|k| k.trim().to_string()).filter(|k| k.len() > 3).take(n).collect();
    if k.is_empty() { String::new() } else { format!("
Related searches: {}", k.join(" · ")) }
}

/// Every post says it is AI-made (Meta restricted Parent Shop for unlabeled AI posts).
/// Text from `AI_LABEL_TEXT` (env) or this default; never empty.
pub const AI_LABEL_DEFAULT: &str = "Made with AI: AI-generated visuals and voice.";

pub fn ai_label() -> String {
    std::env::var("AI_LABEL_TEXT").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| AI_LABEL_DEFAULT.to_string())
}

/// True when the text already carries an AI disclosure.
pub fn has_ai_label(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("made with ai") || t.contains("ai-generated") || t.contains("ai generated")
}

/// Put the AI label first (so cuts never remove it) and keep the whole text within `max` characters.
pub fn with_ai_label(body: &str, max: usize) -> String {
    let label = ai_label();
    let head = format!("{}

", label);
    let room = max.saturating_sub(head.chars().count());
    format!("{}{}", head, truncate(body, room))
}

/// AI label at the END (Facebook/Instagram show only the first caption line, so the hook
/// goes first). The body is cut, never the label. Views fell from ~200 to ~35 per Reel
/// after the label went first on 4 Dec 2026.
pub fn with_ai_label_last(body: &str, max: usize) -> String {
    let tail = format!("

{}", ai_label());
    let room = max.saturating_sub(tail.chars().count());
    format!("{}{}", truncate(body.trim_end(), room), tail)
}

/// 18 Dec 2026 (growth research): the AI label goes LAST everywhere. The first words of a
/// post are what people and search read; the label still always survives cuts.
/// YouTube also gets its own AI toggle (containsSyntheticMedia) in platforms.rs.
fn label_goes_last(_utm_source: &str) -> bool {
    true
}

/// The description often repeats the hook as its first sentence; drop that copy so the
/// caption does not say the same line twice (seen on every Instagram Reel, Dec 2026).
pub fn strip_leading_hook(description: &str, hook: &str) -> String {
    let d = description.trim_start();
    let h = hook.trim();
    if !h.is_empty() && d.len() > h.len() && d.to_lowercase().starts_with(&h.to_lowercase()) {
        let rest = d[h.len()..].trim_start();
        if !rest.is_empty() {
            return rest.to_string();
        }
    }
    description.to_string()
}

/// Drop hashtags at the end of the description: the caption adds its own hashtag line,
/// so they were showing twice.
pub fn strip_trailing_hashtags(text: &str) -> String {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    while words.last().map(|w| w.starts_with('#')).unwrap_or(false) {
        words.pop();
    }
    if words.is_empty() { text.trim().to_string() } else { words.join(" ") }
}

fn caption_limit(utm_source: &str) -> usize {
    match utm_source {
        "bluesky" => 300,
        "pinterest" | "mastodon" | "pixelfed" | "threads" => 500,
        "telegram" => 1024,
        "youtube" => 4900,
        _ => 2200,
    }
}

/// Caption for one platform, always carrying the AI label at the end.
pub fn caption_for(job: &PublishJob, utm_source: &str) -> String {
    let body = caption_body(job, utm_source);
    if utm_source == "youtube" && job.shop == "beauty" && job.reviewed_campaign && job.video_job_id.starts_with("reviewed-yt-v2-") { return body; }
    if label_goes_last(utm_source) {
        with_ai_label_last(&body, caption_limit(utm_source))
    } else {
        with_ai_label(&body, caption_limit(utm_source))
    }
}

/// Caption for one platform. Each platform gets its own opening (hook, question or
/// title) so the same video does not carry identical text everywhere, and most end
/// with a question that invites comments. Instagram and TikTok do not make links
/// clickable, so they say "link in bio"; the others carry the tracked link.
fn caption_body(job: &PublishJob, utm_source: &str) -> String {
    let link = link_for(job, utm_source);
    let note = disclosure();
    let hook = if job.hook.trim().is_empty() { job.title.clone() } else { job.hook.trim().to_string() };
    let desc = strip_trailing_hashtags(&strip_leading_hook(&job.description, &hook));
    let q = job.comment_question.trim();
    let ask = if q.is_empty() { String::new() } else { format!("

{}", q) };
    match utm_source {
        // Short-form Reel / TikTok version: the hook, the caption body, one ask, then the link note.
        "instagram" | "tiktok" if !job.video_key.trim().is_empty() => {
            let ask_line = if q.is_empty() { String::new() } else { format!("{}\n", q) };
            format!("{}\n\n{}\n\n{}Link in bio. {}\n\n{}", hook, desc, ask_line, note, hashtags_text(job, 5))
        }
        "instagram" | "tiktok" => format!(
            "{}

{}{}

Link in bio.
{}

{}",
            hook, desc, ask, note, hashtags_text(job, 5)
        ),
        "pinterest" => {
            // Pinterest: description max 500 characters; the link is a separate field.
            let text = format!("{}

{}{}
{}
{}", job.title, job.description, related_line(job, 2), note, hashtags_text(job, 5));
            truncate(&text, 500)
        }
        // Bluesky: 300 characters; platforms::bluesky_record adds the clickable link.
        "bluesky" => truncate(&format!("{}{}

{}
{}", hook, ask, note, hashtags_text(job, 2)), 300),
        // Telegram 1024, Mastodon/Pixelfed 500: link in the text.
        "telegram" | "mastodon" | "pixelfed" => {
            let max = if utm_source == "telegram" { 1024 } else { 500 };
            let head = truncate(&format!("{}

{}{}", job.title, job.description, ask), max - 160);
            truncate(&format!("{}

{}
{}
{}", head, link, note, hashtags_text(job, 3)), max)
        }
        // Tumblr: tags are sent separately; Dailymotion: long description with the link.
        "tumblr" => format!("{}

{}{}

{}
{}", hook, job.description, ask, link, note),
        "dailymotion" => format!("{}{}

Full guide: {}
{}

{}", job.description, related_line(job, 3), link, note, hashtags_text(job, 5)),
        // Threads: 500 characters, the link goes in the text; one topic tag works best.
        "threads" => {
            let link = link_for(job, "threads");
            let head = truncate(&format!("{}{}

{}", hook, ask, job.description), 300);
            truncate(&format!("{}

{}
{}
{}", head, link, note, hashtags_text(job, 1)), 500)
        }
        "youtube" if job.shop == "beauty" && job.reviewed_campaign && job.video_job_id.starts_with("reviewed-yt-v2-") =>
            format!("{}\n\n{} #Shorts",job.description.trim(),hashtags_text(job, 3)),
        "youtube" if job.shop == "beauty" => {
            let search = " Search for the product or topic from this video.";
            format!(
                "{}\n\nSee the link on our channel profile.{}{}\n{}\n{}\n\n{} #Shorts",
                job.description, search, ask, related_line(job, 3), note, hashtags_text(job, 5)
            )
        }
        // YouTube: Shorts description links are not clickable, so the question comes first
        // (comments help reach); the link is still there for long-form viewers.
        // Keep the reviewed description, disclosure and optional profile CTA intact.
        "youtube" => format!(
            "{}{}
{}
More: {}
{}

{} #Shorts",
            job.description, ask, related_line(job, 3), link, note, hashtags_text(job, 5)
        ),
        "facebook" if job.shop == "beauty" => format!(
            "{}\n\n{}\n\nFull product details: {}\n{}\n\n{}{}",
            job.title, job.description, link, note, hashtags_text(job, 3), ask
        ),
        // Facebook and others: start with the question, then the title.
        _ => {
            let open = if q.is_empty() { job.title.clone() } else { format!("{}

{}", q, job.title) };
            format!("{}

{}

{}
{}

{}", open, job.description, link, note, hashtags_text(job, 3))
        }
    }
}

#[cfg(test)]
mod ai_label_tests {
    use super::*;
    #[test]
    fn label_comes_first_and_survives_cuts() {
        let long = "x".repeat(900);
        for (max, name) in [(300usize, "bluesky"), (500, "threads"), (2200, "facebook")] {
            let c = with_ai_label(&long, max);
            assert!(has_ai_label(&c), "{}", name);
            assert!(c.starts_with(AI_LABEL_DEFAULT));
            assert!(c.chars().count() <= max);
        }
    }
}

#[derive(Debug)]
enum PostError {
    /// Platform not set up or refused. Do not retry — use Telegram.
    Unavailable(String),
    /// Temporary problem. Retry later.
    Retry(String),
}

/// Storage key of the public copy of a job's video. The shared video keeps
/// `sma/<day>/<video_job_id>.mp4`; a short-form version gets its own name from its video key.
fn public_video_key(day: &str, job: &PublishJob) -> String {
    if job.video_key.trim().is_empty() {
        return format!("sma/{}/{}.mp4", day, job.video_job_id);
    }
    let key = crate::models::job_video_key(job);
    let name = key.trim_start_matches("videos/").trim_end_matches(".mp4");
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("sma/{}/{}.mp4", day, name)
}

/// Public link of the video in storage (uploaded once per video), if storage is set up.
async fn public_video_url(client: &Client, job: &PublishJob, video: &Path) -> Option<String> {
    static CACHE: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);
    let b2 = crate::hosting::B2::from_env()?;
    // Cache and upload key follow the video that is posted, so a short-form version and the
    // shared video of one job id never mix.
    let cache_key = crate::models::job_video_key(job);
    if let Ok(g) = CACHE.lock() {
        if let Some(u) = g.as_ref().and_then(|m| m.get(&cache_key)) {
            return Some(u.clone());
        }
    }
    let key = public_video_key(&crate::store::today(), job);
    let result = crate::hosting::upload_b2(client, &b2, video, &key).await;
    match result {
        Ok(url) => {
            if let Ok(mut g) = CACHE.lock() {
                g.get_or_insert_with(HashMap::new).insert(cache_key, url.clone());
            }
            Some(url)
        }
        Err(e) => {
            crate::logger::warn(&format!("publish: could not put the video in storage: {}", e));
            None
        }
    }
}

/// Post with the direct API (the shop's tokens). Returns the post id and who posted it.
async fn post_job(client: &Client, job: &PublishJob, video: &Path) -> Result<(String, &'static str), PostError> {
    use crate::platforms::Outcome;
    let key = platform_key(&job.platform);
    let video_url = if key == "instagram" { public_video_url(client, job, video).await } else { None };
    let caption = caption_for(job, key);
    let link = link_for(job, key);
    match crate::platforms::post(client, key, job, video, &caption, &link, video_url.as_deref()).await {
        Outcome::Posted(id) => Ok((id, "direct")),
        Outcome::Retry(why) => Err(PostError::Retry(why)),
        Outcome::Failed(why) => Err(PostError::Unavailable(why)),
        Outcome::CheckByHand(why) => Err(PostError::Unavailable(why)),
        Outcome::NotConfigured(note) => Err(PostError::Unavailable(format!("direct posting: {}", note))),
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Send the finished video to the owner on Telegram, with captions for each platform.
async fn deliver_manually(client: &Client, video: &Path, jobs: &[&PublishJob]) -> Result<(), String> {
    let first = jobs[0];
    let names: Vec<&str> = jobs.iter().map(|j| j.platform.name()).collect();
    let caption = format!(
        "Post this on: {}\n\n{}",
        names.join(", "),
        caption_for(first, "manual")
    );
    crate::telegram::send_video(client, video, &truncate(&caption, 1000)).await
}

/// Deliver every post whose time has come. Safe to call repeatedly: a post that
/// is delivered changes status, so it is never sent twice.
/// A post this many hours past its time is never sent (it would hit the
/// audience at the wrong hour). It is marked `expired` instead.
pub const MAX_LATE_HOURS: i64 = 6;

/// Pure helper: is a scheduled time more than `hours` before `now`?
pub fn is_stale(scheduled_utc: &str, now: chrono::DateTime<chrono::Utc>, hours: i64) -> bool {
    chrono::DateTime::parse_from_rfc3339(scheduled_utc)
        .map(|t| now.signed_duration_since(t.with_timezone(&chrono::Utc)) > chrono::Duration::hours(hours))
        .unwrap_or(false)
}

/// Mark every open post that is too late as `expired`. Returns how many.
pub fn expire_stale_jobs() -> Result<usize, String> {
    let now = chrono::Utc::now();
    let mut open = load_open_publish_jobs().map_err(|e| e.to_string())?;
    let mut changed = Vec::new();
    for j in open.iter_mut() {
        if is_stale(&j.scheduled_time_utc, now, MAX_LATE_HOURS) {
            j.status = "expired".to_string();
            j.error = Some(format!("more than {} h late - skipped", MAX_LATE_HOURS));
            changed.push(j.clone());
        }
    }
    if !changed.is_empty() {
        save_publish_jobs(&changed).map_err(|e| e.to_string())?;
        crate::logger::warn(&format!("publish: {} post(s) were too late and were expired", changed.len()));
    }
    Ok(changed.len())
}

pub fn publish_due_inner(_state: &PipelineState) -> Result<Vec<PublishJob>, String> {
    let mode = publish_mode();
    if mode == "dry" {
        // Do not expire, update, or mark any jobs as delivered, or create a network client.
        let jobs = crate::store::load_all_read_only("publish").map_err(|e| e.to_string())?;
        return Ok(preview_due_jobs(jobs, chrono::Utc::now()));
    }
    if !local_posting_on() {
        return Err("the cloud posts now (GitHub post-due, laptop post-extras). This old PC flow is off; set ORCHESTRATOR=app only to test it.".to_string());
    }
    let _ = expire_stale_jobs();
    let now = chrono::Utc::now();
    let mut open = load_open_publish_jobs().map_err(|e| e.to_string())?;
    let videos = load_all_video_jobs().map_err(|e| e.to_string())?;
    let client = crate::runtime::http_client();

    let due_idx: Vec<usize> = open
        .iter()
        .enumerate()
        .filter(|(_, j)| {
            if crate::beauty_yt::scoped(&j.shop, &j.platform) { return false; }
            chrono::DateTime::parse_from_rfc3339(&j.scheduled_time_utc)
                .map(|t| t.with_timezone(&chrono::Utc) <= now)
                .unwrap_or(true) // an unreadable time must not block the post forever
        })
        .map(|(i, _)| i)
        .collect();
    if due_idx.is_empty() {
        return Ok(Vec::new());
    }

    let mut touched: Vec<usize> = Vec::new();
    // jobs that need the Telegram fallback, grouped per video
    let mut manual: HashMap<String, Vec<usize>> = HashMap::new();

    for &i in &due_idx {
        let video_path = videos
            .iter()
            .find(|v| v.id == open[i].video_job_id)
            .map(|v| v.output_path.clone())
            .unwrap_or_default();
        if video_path.is_empty() || !Path::new(&video_path).exists() {
            open[i].status = "failed".to_string();
            open[i].error = Some("video file is missing".to_string());
            touched.push(i);
            continue;
        }

        if mode == "telegram" {
            manual.entry(open[i].video_job_id.clone()).or_default().push(i);
            continue;
        }

        match crate::runtime::block_on(post_job(&client, &open[i], Path::new(&video_path))) {
            Ok((post_id, via)) => {
                open[i].status = "posted".to_string();
                open[i].post_id = Some(post_id);
                open[i].error = None;
                open[i].delivered_via = Some(via.to_string());
                crate::logger::info(&format!("publish: {} posted via {} ({})", open[i].platform.name(), via, open[i].title));
                touched.push(i);
            }
            Err(PostError::Unavailable(why)) => {
                open[i].error = Some(why.clone());
                if mode == "auto" {
                    manual.entry(open[i].video_job_id.clone()).or_default().push(i);
                } else {
                    open[i].attempts += 1;
                    if open[i].attempts >= MAX_ATTEMPTS {
                        open[i].status = "failed".to_string();
                    }
                    touched.push(i);
                }
            }
            Err(PostError::Retry(why)) => {
                crate::logger::warn(&format!("publish: {} will retry: {}", open[i].platform.name(), why));
                open[i].attempts += 1;
                open[i].error = Some(why);
                if open[i].attempts >= MAX_ATTEMPTS {
                    if mode == "auto" {
                        manual.entry(open[i].video_job_id.clone()).or_default().push(i);
                    } else {
                        open[i].status = "failed".to_string();
                    }
                }
                touched.push(i);
            }
        }
    }

    // Telegram fallback: ONE message per video, covering all its platforms.
    for (video_id, idxs) in manual {
        let video_path = videos.iter().find(|v| v.id == video_id).map(|v| v.output_path.clone()).unwrap_or_default();
        let refs: Vec<&PublishJob> = idxs.iter().map(|&i| &open[i]).collect();
        let sent = crate::runtime::block_on(deliver_manually(&client, Path::new(&video_path), &refs));
        for &i in &idxs {
            match &sent {
                Ok(()) => {
                    open[i].status = "manual".to_string();
                    open[i].delivered_via = Some("telegram".to_string());
                    open[i].error = None;
                }
                Err(e) => {
                    // Telegram being unreachable is not the post's fault: keep it
                    // waiting (the scheduler backs off) instead of burning retries.
                    open[i].error = Some(format!("Telegram: {}", e));
                }
            }
            touched.push(i);
        }
        match sent {
            Ok(()) => crate::logger::info(&format!("publish: sent video to Telegram for manual posting ({} platforms)", idxs.len())),
            Err(e) => {
                let hint = if e.contains("chat not found") { " -> Open your configured Telegram bot in Telegram and press Start (or fix TELEGRAM_CHAT_ID)." } else { "" };
                crate::logger::error(&format!("publish: Telegram delivery failed: {}{}", e, hint));
            }
        }
    }

    touched.sort_unstable();
    touched.dedup();
    let changed: Vec<PublishJob> = touched.iter().map(|&i| open[i].clone()).collect();
    save_publish_jobs(&changed).map_err(|e| e.to_string())?;
    // Nothing got delivered and something went wrong: tell the scheduler so it
    // backs off (30s, 60s ... 30 min) instead of trying again in 20 seconds.
    let delivered = changed.iter().any(|j| j.status == "posted" || j.status == "manual");
    if !delivered {
        if let Some(why) = changed.iter().find_map(|j| j.error.clone()) {
            return Err(why);
        }
    }
    Ok(changed)
}

/// True when at least one scheduled post is due now.
pub fn publish_needed() -> bool {
    let now = chrono::Utc::now();
    load_open_publish_jobs()
        .unwrap_or_default()
        .iter()
        .any(|j| {
            if crate::beauty_yt::scoped(&j.shop, &j.platform) { return false; }
            chrono::DateTime::parse_from_rfc3339(&j.scheduled_time_utc)
                .map(|t| t.with_timezone(&chrono::Utc) <= now)
                .unwrap_or(true)
        })
}

// -----------------------------------------------------------------------------
// Tauri commands
// -----------------------------------------------------------------------------

/// Once every few hours: delete old videos from storage.
pub fn store_cleanup_if_due() {
    static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    if now - LAST.load(std::sync::atomic::Ordering::Relaxed) < 6 * 3600 {
        return;
    }
    LAST.store(now, std::sync::atomic::Ordering::Relaxed);
    if let Some(b2) = crate::hosting::B2::from_env() {
        let client = crate::runtime::http_client();
        match crate::runtime::block_on(crate::hosting::cleanup_b2(&client, &b2, 7)) {
            Ok(n) if n > 0 => crate::logger::info(&format!("b2: deleted {} old video(s)", n)),
            Ok(_) => {}
            Err(e) => crate::logger::warn(&format!("b2: cleanup failed: {}", e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_job() -> PublishJob {
        let mut job = PublishJob::new(
            "v1", "beauty", Platform::TikTok, "Skin care tips", "Simple routine", vec!["kbeauty".into(), "#skincare".into()], "2026-01-01T00:00:00Z",
        );
        job.target_path = "/products/example-hydrating-essence".to_string();
        job
    }

    #[test]
    fn publish_mode_requires_explicit_opt_in() {
        for value in [None, Some(""), Some("auto"), Some("typo"), Some("dry")] {
            assert_eq!(normalized_publish_mode(value), "dry");
        }
        assert_eq!(normalized_publish_mode(Some(" LIVE ")), "live");
        assert_eq!(normalized_publish_mode(Some("telegram")), "telegram");
    }

    #[test]
    fn dry_preview_does_not_mark_or_claim_a_real_job() {
        let now = chrono::Utc::now();
        let mut due = sample_job();
        due.status = "scheduled".into();
        due.scheduled_time_utc = (now - chrono::Duration::minutes(5)).to_rfc3339();
        let mut future = due.clone();
        future.scheduled_time_utc = (now + chrono::Duration::hours(1)).to_rfc3339();
        let mut invalid = due.clone();
        invalid.scheduled_time_utc = "invalid".into();
        let result = preview_due_jobs(vec![due.clone(), future, invalid], now);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].status, "dry-run");
        assert!(result[0].post_id.is_none());
        assert_eq!(due.status, "scheduled");
        assert!(due.post_id.is_none());
    }

    #[test]
    fn every_shop_and_platform_gets_the_ai_label() {
        let mut job = sample_job();
        job.description = "d".repeat(900);
        for shop in ["beauty", "parent"] {
            job.shop = shop.to_string();
            for p in ["facebook", "instagram", "tiktok", "pinterest", "bluesky", "telegram", "mastodon", "pixelfed", "tumblr", "dailymotion", "threads", "youtube"] {
                let c = caption_for(&job, p);
                assert!(c.ends_with(AI_LABEL_DEFAULT), "{shop} {p}");
                assert!(!c.starts_with(AI_LABEL_DEFAULT), "{shop} {p}");
            }
        }
    }

    #[test]
    fn research_search_phrases_reach_the_posts() {
        let mut job = sample_job();
        job.keywords = vec!["snail mucin for dry skin".into(), "KBeauty".into(), "example hydrating essence essence".into()];
        let tags = search_tags(&job, 15, 450);
        assert_eq!(tags[0], "snail mucin for dry skin");
        assert_eq!(tags.iter().filter(|t| t.eq_ignore_ascii_case("kbeauty")).count(), 1);
        assert!(tags.contains(&"skincare".to_string()));
        assert!(search_tags(&job, 2, 450).len() == 2 && search_tags(&job, 15, 30).join(",").len() <= 30);
        for p in ["youtube", "pinterest", "dailymotion"] {
            assert!(caption_for(&job, p).contains("Related searches: snail mucin for dry skin"), "{}", p);
        }
        assert!(!caption_for(&sample_job(), "youtube").contains("Related searches"));
    }

    #[test]
    fn beauty_shorts_use_the_profile_link() {
        let caption = caption_for(&sample_job(), "youtube");
        assert!(caption.contains("See the link on our channel profile"));
        assert!(!caption.contains("https://"));
    }

    #[test]
    fn caption_has_title_link_and_tags() {
        let job = sample_job();
        let c = caption_for(&job, "facebook");
        assert!(c.contains("Skin care tips"));
        assert!(c.contains("https://beauty.example.invalid/products/example-hydrating-essence?utm_source=facebook"));
        assert!(c.contains("#kbeauty #skincare"));
        assert!(c.contains("commission"));
    }

    #[test]
    fn platforms_open_differently_and_ask_a_question() {
        let mut job = sample_job();
        job.hook = "Your toner is doing nothing".into();
        job.comment_question = "Toner or essence first?".into();
        let fb = caption_for(&job, "facebook");
        let ig = caption_for(&job, "instagram");
        let bs = caption_for(&job, "bluesky");
        // Every platform opens with its own text and ends with the AI label.
        assert!(fb.ends_with(AI_LABEL_DEFAULT) && ig.ends_with(AI_LABEL_DEFAULT) && bs.ends_with(AI_LABEL_DEFAULT));
        assert!(!fb.starts_with(AI_LABEL_DEFAULT) && !ig.starts_with(AI_LABEL_DEFAULT));
        assert!(fb.contains("Toner or essence first?"));
        assert!(ig.contains("Your toner is doing nothing"));
        assert!(caption_for(&job, "youtube").contains("Toner or essence first?"));
        assert!(bs.chars().count() <= 300);
        assert_ne!(fb.lines().next(), ig.lines().next());
    }

    #[test]
    fn instagram_and_tiktok_say_link_in_bio() {
        let job = sample_job();
        for p in ["instagram", "tiktok"] {
            let c = caption_for(&job, p);
            assert!(c.contains("Link in bio"));
            assert_eq!(strip_leading_hook("Dull skin? Stop this habit. We bust the myth.", "Dull skin? Stop this habit."), "We bust the myth.");
            assert_eq!(strip_leading_hook("Other text.", "Dull skin?"), "Other text.");
            assert_eq!(strip_trailing_hashtags("Pick the right pad. #SampleBrand #KBeauty"), "Pick the right pad.");
            assert!(!c.contains("http"));
        }
    }

    #[test]
    fn short_form_instagram_caption_has_hook_ask_and_label_last() {
        let mut job = sample_job();
        job.platform = Platform::Instagram;
        job.video_key = "videos/v1-instagram.mp4".into();
        job.hook = "You're wasting half of your sheet mask. Skin care fix".into();
        job.description = "Fold it, press it, save the rest for tomorrow.".into();
        job.comment_question = "Save this for tonight".into();
        job.hashtags = ["#routinecheck", "#kbeauty", "#sheetmask", "#skincare", "#koreanskincare", "#extra1", "#extra2"].iter().map(|s| s.to_string()).collect();
        let c = caption_for(&job, "instagram");
        assert!(c.starts_with("You're wasting half of your sheet mask. Skin care fix"));
        assert!(c.contains("Save this for tonight"));
        assert!(c.contains("Link in bio."));
        assert!(c.ends_with(AI_LABEL_DEFAULT));
        assert!(!c.contains("http"));
        assert!(c.matches('#').count() <= 5, "{c}");
        // Without a video key the old caption is used (no ask line directly before "Link in bio.").
        job.video_key.clear();
        let old = caption_for(&job, "instagram");
        assert!(old.contains("Link in bio."));
        assert_ne!(old, c);
    }

    #[test]
    fn short_form_caption_omits_an_empty_ask_line() {
        let mut job = sample_job();
        job.video_key = "videos/v1-tiktok.mp4".into();
        job.hook = "Stop buying these".into();
        job.description = "Keep the toner, skip the rest.".into();
        job.comment_question = String::new();
        let c = caption_for(&job, "tiktok");
        assert!(c.contains("Keep the toner, skip the rest.\n\nLink in bio."), "{c}");
    }

    #[test]
    fn public_video_key_is_per_video() {
        let mut job = sample_job();
        assert_eq!(public_video_key("2026-12-18", &job), "sma/2026-12-18/v1.mp4");
        job.video_key = "videos/v1-instagram.mp4".into();
        assert_eq!(public_video_key("2026-12-18", &job), "sma/2026-12-18/v1-instagram.mp4");
    }

    #[test]
    fn pinterest_caption_is_capped_and_youtube_has_shorts() {
        let mut job = sample_job();
        job.description = "x".repeat(900);
        assert!(caption_for(&job, "pinterest").chars().count() <= 500);
        assert!(caption_for(&sample_job(), "youtube").contains("#Shorts"));
    }

    #[test]
    fn each_platform_has_a_distinct_key() {
        let keys: std::collections::HashSet<_> = PLATFORMS.iter().map(platform_key).collect();
        assert_eq!(keys.len(), PLATFORMS.len());
    }

    #[test]
    fn late_posts_expire_after_six_hours() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-23T12:00:00+00:00").unwrap().with_timezone(&chrono::Utc);
        assert!(!is_stale("2026-11-23T08:00:00+00:00", now, 6)); // 4 h late
        assert!(is_stale("2026-11-23T05:00:00+00:00", now, 6)); // 7 h late
        assert!(!is_stale("2026-11-23T20:00:00+00:00", now, 6)); // future
        assert!(!is_stale("garbage", now, 6));
    }
}
