// ============================================================================
// Shared Data Models — Social Media Automation
// ============================================================================

use serde::{Deserialize, Serialize};
use std::fs;

// -----------------------------------------------------------------------------
// Pipeline Targets — single source of truth for daily goals
// -----------------------------------------------------------------------------

/// Videos made per shop per day. Set VIDEOS_PER_SHOP (1 to 6); default 2.
pub fn videos_per_shop() -> u32 {
    std::env::var("VIDEOS_PER_SHOP")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(|n| n.clamp(1, 6))
        .unwrap_or(2)
}
/// Total video concepts targeted per day (all shops).
pub fn target_concepts() -> u32 {
    videos_per_shop() * active_shops().len() as u32
}
/// Total videos targeted per day across all shops.
pub fn target_videos() -> u32 {
    videos_per_shop() * active_shops().len() as u32
}
/// Platforms each video is published to.
pub const PLATFORMS_PER_VIDEO: u32 = 5;

// -----------------------------------------------------------------------------
// Video Concept — output of the research stage, input to video generation
// -----------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VideoConcept {
    pub id: String,
    pub shop: String, // "beauty" or "parent"
    pub title: String,
    pub description: String,
    pub hashtags: Vec<String>,
    pub keywords: Vec<String>,
    pub platforms: Vec<String>, // tiktok, instagram, facebook, pinterest, youtube
    pub post_time_utc: String,  // ISO 8601
    pub seo_score: u32,         // 0-100
    pub source: String,         // "gemini" or "deepseek"
    pub created_at: String,
    /// First on-screen line (the hook that stops the scroll).
    #[serde(default)]
    pub hook: String,
    /// 3-5 short on-screen text lines that carry the video (no voice needed).
    #[serde(default)]
    pub script_lines: Vec<String>,
    /// Search words for stock footage (e.g. "skincare routine close up").
    #[serde(default)]
    pub footage_query: String,
    /// The page on the shop site this video sends people to, e.g. "/products/example-hydrating-essence".
    #[serde(default)]
    pub target_path: String,
    /// Story format the AI picked, e.g. "3 mistakes", "routine in 4 steps".
    #[serde(default)]
    pub format: String,
    /// The shot list: one voice line + one on-screen line + stock search words per shot.
    #[serde(default)]
    pub shots: Vec<Shot>,
    /// Last spoken/on-screen line that sends people to the shop.
    #[serde(default)]
    pub cta: String,
    /// Which hook pattern the hook uses (e.g. "mistake", "curiosity"), so repeats can be avoided.
    #[serde(default)]
    pub hook_pattern: String,
    /// A short question for viewers to answer in the comments.
    #[serde(default)]
    pub comment_question: String,
    /// Instagram Reels / TikTok versions of this video (study 15-18 Dec 2026). Only the ones
    /// that were rendered and uploaded (video_key set) are used; every other platform keeps
    /// the shared video above. Empty = Instagram and TikTok also use the shared video.
    #[serde(default)]
    pub short_forms: Vec<ShortForm>,
}

/// One Instagram Reel or TikTok version of a concept: its own hook, shots, length and
/// caption, built from the platform rules in `shortform::rules`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ShortForm {
    /// "instagram" or "tiktok".
    pub platform: String,
    /// A format id from `shortform::rules::formats(platform)`.
    pub format: String,
    /// A pattern id from `shortform::rules::patterns(platform)`.
    pub hook_pattern: String,
    /// 2-8 words shown from the first frame, readable with the sound off.
    pub hook: String,
    /// What the first second shows (extreme macro of a glossy texture, product dots on skin,
    /// product in ice, split face, flat-lay ...). Also the first shot's picture prompt.
    #[serde(default)]
    pub first_visual: String,
    /// TikTok check: the first second shows a "result", a "question" or a "mistake".
    #[serde(default)]
    pub opens_with: String,
    /// Music only, no voice-over (flat-lays, texture clips).
    #[serde(default)]
    pub no_voice: bool,
    pub shots: Vec<Shot>,
    /// Split screen first shot (fast vs slow, wrong vs right).
    #[serde(default)]
    pub split: Option<SplitShot>,
    /// Site paths of real catalog products shown as photos (flat-lay, ranking), e.g. "/products/x".
    #[serde(default)]
    pub products: Vec<String>,
    /// Last on-screen (and spoken) line.
    #[serde(default)]
    pub cta: String,
    /// Caption first line: the hook again, with search words (skin care, Korean skincare,
    /// the product or ingredient).
    #[serde(default)]
    pub caption_first_line: String,
    /// Caption body (after the first line).
    #[serde(default)]
    pub caption: String,
    /// Exactly one clear ask ("Save this for tonight", "Send this to a friend", a comment question).
    #[serde(default)]
    pub ask: String,
    /// 3-5 specific hashtags, with '#'.
    #[serde(default)]
    pub hashtags: Vec<String>,
    /// One small question left open for the comments.
    #[serde(default)]
    pub comment_question: String,
    /// Why someone saves it: "steps", "list" or "warning".
    #[serde(default)]
    pub save_reason: String,
    /// TikTok: the pinned comment reply that names the product (never named in the first second).
    #[serde(default)]
    pub comment_reply: String,
    /// "Skin care 101, part N" series number (0 = not a series).
    #[serde(default)]
    pub series_part: u32,
    /// Storage key after upload, e.g. "videos/<id>-instagram.mp4". Empty = not rendered.
    #[serde(default)]
    pub video_key: String,
}

/// Left/right halves of a split-screen shot.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SplitShot {
    pub left_label: String,
    pub right_label: String,
    pub left_prompt: String,
    pub right_prompt: String,
}

impl VideoConcept {
    /// The rendered short-form version for "instagram" / "tiktok", if any.
    pub fn short_for(&self, platform: &str) -> Option<&ShortForm> {
        self.short_forms.iter().find(|s| s.platform == platform && !s.video_key.is_empty())
    }
}

/// A stable pick in 0..n from a text seed (FNV-1a), so the same video always gets the
/// same voice / look on every machine, while different videos spread across the options.
pub fn pick_index(seed: &str, salt: &str, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes().chain(salt.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h % n as u64) as usize
}

/// One shot of a video: what is said, what is shown as text, what footage to find.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Shot {
    pub voice: String,
    pub on_screen: String,
    pub footage_query: String,
    /// What a realistic photo for this shot shows (people, place, action, angle). Used for AI pictures.
    #[serde(default)]
    pub image_prompt: String,
}

impl VideoConcept {
    #[allow(dead_code)] // used by tests
    pub fn new(shop: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            shop: shop.to_string(),
            title: String::new(),
            description: String::new(),
            hashtags: Vec::new(),
            keywords: Vec::new(),
            platforms: vec!["tiktok".to_string(), "instagram".to_string(), "facebook".to_string(), "pinterest".to_string(), "youtube".to_string()],
            post_time_utc: String::new(),
            seo_score: 0,
            source: String::new(),
            created_at: chrono::Utc::now().to_rfc3339(),
            hook: String::new(),
            script_lines: Vec::new(),
            footage_query: String::new(),
            target_path: String::new(),
            format: String::new(),
            shots: Vec::new(),
            cta: String::new(),
            hook_pattern: String::new(),
            comment_question: String::new(),
            short_forms: Vec::new(),
        }
    }
}

// -----------------------------------------------------------------------------
// Research Result — raw output from AI research
// -----------------------------------------------------------------------------

// -----------------------------------------------------------------------------
// Local Storage — save/load concepts as JSON (no database, lightweight)
// -----------------------------------------------------------------------------

/// The project folder: SMA_PROJECT_ROOT if set, otherwise the nearest folder above
/// the program that contains Cargo.toml (works for target/debug and target/release),
/// otherwise the folder the program lives in. Data therefore never ends up inside
/// `target/`, which `cargo clean` wipes. (The old code went one level too short.)
pub fn project_root() -> std::io::Result<std::path::PathBuf> {
    // Test builds never touch the real project data.
    if cfg!(test) {
        let p = std::env::temp_dir().join("sma-tests");
        fs::create_dir_all(&p)?;
        return Ok(p);
    }
    static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    if let Some(r) = ROOT.get() {
        return Ok(r.clone());
    }
    let root = if let Ok(root) = std::env::var("SMA_PROJECT_ROOT") {
        std::path::PathBuf::from(root)
    } else {
        let exe = std::env::current_exe()?;
        let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        exe_dir
            .ancestors()
            .take(5)
            .find(|d| d.join("Cargo.toml").exists() && d.join("src").is_dir())
            .map(|d| d.to_path_buf())
            .unwrap_or(exe_dir)
    };
    fs::create_dir_all(&root)?;
    let _ = ROOT.set(root.clone());
    Ok(root)
}

pub fn concepts_dir() -> std::io::Result<std::path::PathBuf> {
    let dir = project_root()?.join("data").join("concepts");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Save concepts (insert new, replace same id). Never duplicates.
pub fn save_concepts(concepts: &[VideoConcept]) -> std::io::Result<()> {
    crate::store::upsert("concepts", concepts, |c| c.id.clone())
}

pub fn load_concepts_for_today() -> std::io::Result<Vec<VideoConcept>> {
    let all: Vec<VideoConcept> = crate::store::load_all("concepts")?;
    Ok(all.into_iter().filter(|c| crate::store::is_today(&c.created_at)).collect())
}

pub fn concept_count_today() -> std::io::Result<u32> {
    let concepts = load_concepts_for_today()?;
    Ok(concepts.len() as u32)
}

// -----------------------------------------------------------------------------
// Shop Config — per-shop research settings
// -----------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ShopConfig {
    pub id: &'static str,
    pub name: &'static str,
    pub niche: &'static str,
    pub website: &'static str,
    #[allow(dead_code)] // kept for future affiliate-link captions
    pub amazon_affiliate_tag: &'static str,
}

impl ShopConfig {
    /// Store URL comes from the user's configuration, or a non-routable example domain.
    pub fn website(&self) -> &'static str {
        static BEAUTY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        static PARENT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let (key, cell) = if self.id == "parent" {
            ("SHOP_PARENT_WEBSITE", &PARENT)
        } else {
            ("SHOP_BEAUTY_WEBSITE", &BEAUTY)
        };
        cell.get_or_init(|| {
            let value = std::env::var(key).unwrap_or_default();
            let candidate = value.trim().trim_end_matches('/');
            let valid = reqwest::Url::parse(candidate).ok().is_some_and(|u|
                u.scheme() == "https" && u.host_str().is_some() &&
                u.username().is_empty() && u.password().is_none() &&
                u.query().is_none() && u.fragment().is_none() && u.path() == "/");
            if valid { candidate.to_string() } else { self.website.trim_end_matches('/').to_string() }
        }).as_str()
    }
    pub fn domain(&self) -> &'static str {
        self.website().trim_start_matches("https://").trim_end_matches('/')
    }
}

pub const SHOP_BEAUTY: ShopConfig = ShopConfig {
    id: "beauty",
    name: "Beauty Products",
    niche: "skincare, beauty, skin care, cosmetics",
    website: "https://beauty.example.invalid/",
    amazon_affiliate_tag: "",
};

pub const SHOP_PARENT: ShopConfig = ShopConfig {
    id: "parent",
    name: "Parent Shop",
    niche: "baby products, parenting, toddler gear, family",
    website: "https://parent.example.invalid/",
    amazon_affiliate_tag: "",
};

pub const ALL_SHOPS: [ShopConfig; 2] = [SHOP_BEAUTY, SHOP_PARENT];

/// Select which example shop categories are active. `SMA_SHOPS=beauty,parent` turns a shop back on; default is Skin Care only.
/// Inactive shops get no research, no videos, no posts and no marketing jobs.
pub fn active_shops() -> Vec<&'static ShopConfig> {
    let list = std::env::var("SMA_SHOPS").unwrap_or_default();
    active_shops_from(&list)
}

pub fn active_shops_from(list: &str) -> Vec<&'static ShopConfig> {
    let wanted: Vec<String> = list.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    let wanted = if wanted.is_empty() { vec!["beauty".to_string()] } else { wanted };
    ALL_SHOPS.iter().filter(|s| wanted.iter().any(|w| w == s.id)).collect()
}

pub fn shop_active(shop_id: &str) -> bool {
    active_shops().iter().any(|s| s.id == shop_id)
}

// -----------------------------------------------------------------------------
// Quota Info — shared between main.rs and frontend
// -----------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
pub struct QuotaInfo {
    pub name: String,
    pub value: u32,
    pub limit: u32,
    pub percentage: u32,
    pub hint: String,
}

// -----------------------------------------------------------------------------
// Posting Time Windows — USA / Europe / UK peak times
// -----------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct TimeWindow {
    pub region: &'static str,
    pub start_utc: u32, // hour in UTC
    pub end_utc: u32,
}

pub const POSTING_WINDOWS: [TimeWindow; 4] = [
    TimeWindow { region: "All 3 (overlap)", start_utc: 17, end_utc: 18 }, // 12-1 PM US Eastern = 5-6 PM UK = 6-7 PM CET (winter)
    TimeWindow { region: "USA (EST)", start_utc: 0, end_utc: 3 },      // 7-10 PM US Eastern
    TimeWindow { region: "UK (GMT)", start_utc: 19, end_utc: 22 },     // 7-10 PM UK
    TimeWindow { region: "Europe (CET)", start_utc: 18, end_utc: 21 }, // 7-10 PM Central Europe
];

// -----------------------------------------------------------------------------
// Phase 2 — Video Generation Models
// -----------------------------------------------------------------------------

/// How a video was made. Both ways run on this PC with ffmpeg and cost nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VideoSource {
    /// Free Pixabay stock footage + on-screen text, assembled by ffmpeg.
    Stock,
    /// Animated colour background + on-screen text (needs no key at all).
    Cards,
    /// Realistic pictures made on this PC (ComfyUI + Z-Image Turbo), with motion; strong stock matches mixed in.
    #[serde(rename = "AiPictures")]
    AiPictures,
    /// Owner-supplied product footage opens the video.
    ProductOpening,
}

impl VideoSource {
    pub fn name(&self) -> &'static str {
        match self {
            VideoSource::Stock => "Stock footage (Pixabay)",
            VideoSource::Cards => "Text cards (ffmpeg)",
            VideoSource::AiPictures => "AI pictures (Z-Image, local)",
            VideoSource::ProductOpening => "Original product opening",
        }
    }

    pub fn hint(&self) -> &'static str {
        match self {
            VideoSource::Stock => "Free Pixabay clips + captions. Needs a free key.",
            VideoSource::Cards => "Animated background + captions. No key needed.",
            VideoSource::AiPictures => "Realistic pictures made on this PC with ComfyUI. Needs tools/comfyui.",
            VideoSource::ProductOpening => "Owner-supplied product footage with narrated captions.",
        }
    }
}

/// A video generation job tracked in the pipeline
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoJob {
    pub id: String,
    pub concept_id: String, // link to VideoConcept.id
    pub shop: String,
    pub source: VideoSource,
    pub status: String, // pending, generating, complete, failed
    pub output_path: String,
    pub title: String,
    pub error: Option<String>,
    pub created_at: String,
}

impl VideoJob {
    pub fn new(concept_id: &str, shop: &str, source: VideoSource, title: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            concept_id: concept_id.to_string(),
            shop: shop.to_string(),
            source,
            status: "pending".to_string(),
            output_path: String::new(),
            title: title.to_string(),
            error: None,
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// Track daily usage per source
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceUsage {
    pub source: VideoSource,
    pub used_today: u32,
    pub limit: u32,
}

impl SourceUsage {
    pub fn remaining(&self) -> u32 {
        self.limit.saturating_sub(self.used_today)
    }

    pub fn percentage(&self) -> u32 {
        if self.limit == 0 { 0 }
        else { ((self.used_today as f32 / self.limit as f32) * 100.0) as u32 }
    }
}

// -----------------------------------------------------------------------------
// Video Storage — save/load video jobs as JSON
// -----------------------------------------------------------------------------

pub fn videos_dir() -> std::io::Result<std::path::PathBuf> {
    let dir = project_root()?.join("data").join("videos");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn save_video_jobs(jobs: &[VideoJob]) -> std::io::Result<()> {
    crate::store::upsert("videos", jobs, |j| j.id.clone())
}

pub fn load_video_jobs_today() -> std::io::Result<Vec<VideoJob>> {
    let all: Vec<VideoJob> = crate::store::load_all("videos")?;
    Ok(all.into_iter().filter(|j| crate::store::is_today(&j.created_at)).collect())
}

/// Every video job ever saved (the publisher needs files from earlier days too).
pub fn load_all_video_jobs() -> std::io::Result<Vec<VideoJob>> {
    crate::store::load_all("videos")
}

pub fn ready_video_count_today() -> std::io::Result<u32> {
    let jobs = load_video_jobs_today()?;
    Ok(jobs.iter().filter(|j| j.status == "complete").count() as u32)
}

// -----------------------------------------------------------------------------
// Phase 3 — Scheduling & Auto-Publish Models
// -----------------------------------------------------------------------------

/// Target social media platform
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Platform {
    TikTok,
    Instagram,
    Facebook,
    Pinterest,
    YouTube,
    Bluesky,
    Threads,
    Telegram,
    Mastodon,
    Pixelfed,
    Tumblr,
    Dailymotion,
}

impl Platform {
    pub fn name(&self) -> &'static str {
        match self {
            Platform::TikTok => "TikTok",
            Platform::Instagram => "Instagram",
            Platform::Facebook => "Facebook",
            Platform::Pinterest => "Pinterest",
            Platform::YouTube => "YouTube",
            Platform::Bluesky => "Bluesky",
            Platform::Threads => "Threads",
            Platform::Telegram => "Telegram",
            Platform::Mastodon => "Mastodon",
            Platform::Pixelfed => "Pixelfed",
            Platform::Tumblr => "Tumblr",
            Platform::Dailymotion => "Dailymotion",
        }
    }
}

/// A scheduled post job — links a VideoJob to a platform + publish time
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishJob {
    pub id: String,
    pub video_job_id: String,
    /// Reviewed campaigns use only their explicitly selected platforms.
    #[serde(default)]
    pub reviewed_campaign: bool,
    pub shop: String,
    pub platform: Platform,
    pub title: String,
    pub description: String,
    pub hashtags: Vec<String>,
    pub scheduled_time_utc: String, // ISO 8601
    pub status: String, // pending, scheduled, posted, failed
    pub post_id: Option<String>, // platform post ID after publishing
    pub error: Option<String>,
    pub created_at: String,
    /// How many times posting was tried.
    #[serde(default)]
    pub attempts: u32,
    /// How it was delivered: "direct" (posted by the app) or "telegram" (sent to you to post by hand).
    #[serde(default)]
    pub delivered_via: Option<String>,
    /// Page on the shop site this post links to (from the concept).
    #[serde(default)]
    pub target_path: String,
    /// The video's spoken hook (first line of some captions).
    #[serde(default)]
    pub hook: String,
    /// A question that invites comments.
    #[serde(default)]
    pub comment_question: String,
    /// Real search phrases from research (autocomplete, Bing, our own search terms):
    /// used as YouTube/Dailymotion/Tumblr tags and a "Related searches" line (3 Dec 2026).
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Storage key of this job's own video (Instagram/TikTok short-form version).
    /// Empty = the shared video `videos/<video_job_id>.mp4`. Use `job_video_key`.
    #[serde(default)]
    pub video_key: String,
    /// TikTok: pinned comment reply that names the product.
    #[serde(default)]
    pub comment_reply: String,
    /// Things to do by hand before/after posting (TikTok batch checklist).
    #[serde(default)]
    pub post_notes: Vec<String>,
    /// Short-form format and hook pattern ids (for per-format results).
    #[serde(default)]
    pub short_format: String,
    #[serde(default)]
    pub short_pattern: String,
}

/// The storage key of the video a job posts.
pub fn job_video_key(job: &PublishJob) -> String {
    if job.video_key.trim().is_empty() {
        format!("videos/{}.mp4", job.video_job_id)
    } else {
        job.video_key.trim().to_string()
    }
}

impl PublishJob {
    pub fn new(
        video_job_id: &str,
        shop: &str,
        platform: Platform,
        title: &str,
        description: &str,
        hashtags: Vec<String>,
        scheduled_time_utc: &str,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            video_job_id: video_job_id.to_string(),
            reviewed_campaign: false,
            shop: shop.to_string(),
            platform,
            title: title.to_string(),
            description: description.to_string(),
            hashtags,
            scheduled_time_utc: scheduled_time_utc.to_string(),
            status: "pending".to_string(),
            post_id: None,
            error: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            attempts: 0,
            delivered_via: None,
            target_path: String::new(),
            hook: String::new(),
            comment_question: String::new(),
            keywords: Vec::new(),
            video_key: String::new(),
            comment_reply: String::new(),
            post_notes: Vec::new(),
            short_format: String::new(),
            short_pattern: String::new(),
        }
    }
}

/// Best posting hour (UTC) for each audience region, in the evening there.
/// USA 8pm US-Eastern ≈ 01:00 UTC; UK 8pm ≈ 20:00 UTC; Europe 8pm CET ≈ 19:00 UTC.
pub fn region_target_hour_utc(region: &str) -> u32 {
    match region {
        "USA (EST)" => 1,
        "UK (GMT)" => 20,
        "Europe (CET)" => 19,
        _ => 1,
    }
}

/// Next posting slot for `region` that is at least 10 minutes in the future.
/// `slot` (0,1,2…) spaces several videos for the same region 2 hours apart (each one earlier in the evening), and
/// `shop_offset_min` keeps the two shops from posting in the same minute.
pub fn next_slot_from(
    now: chrono::DateTime<chrono::Utc>,
    region: &str,
    slot: u32,
    shop_offset_min: u32,
) -> chrono::DateTime<chrono::Utc> {
    let hour = (region_target_hour_utc(region) + 24 - (slot * 2) % 24) % 24;
    let day_zero = now.date_naive();
    let mut candidate = day_zero
        .and_hms_opt(hour, shop_offset_min.min(59), 0)
        .map(|t| t.and_utc())
        .unwrap_or(now);
    let earliest = now + chrono::Duration::minutes(10);
    while candidate < earliest {
        candidate += chrono::Duration::days(1);
    }
    candidate
}

pub fn next_posting_time(region: &str) -> String {
    if region == OVERLAP_REGION {
        return next_platform_slot(chrono::Utc::now(), "tiktok", 0, 0).to_rfc3339();
    }
    next_slot_from(chrono::Utc::now(), region, 0, 0).to_rfc3339()
}

// -----------------------------------------------------------------------------
// Best-time slots per platform (researched 2026-11-24, see docs/POSTING_TIMES.md)
// -----------------------------------------------------------------------------
//
// One video goes to each platform once, so the goal is a moment when USA, UK
// and Europe are all awake: 12:30 PM US Eastern = 5:30 PM UK = 6:30 PM Central
// Europe. The 2nd and 3rd video of the day use the UK/Europe evening and the
// US evening. Times are LOCAL to the named region and follow summer/winter time.

pub const OVERLAP_REGION: &str = "All 3 (overlap)";

#[derive(Clone, Copy, Debug)]
pub struct PostSlot {
    pub region: &'static str, // "USA (EST)" | "UK (GMT)" | "Europe (CET)"
    pub hour: u32,            // local hour in that region
    pub minute: u32,
}

const fn s(region: &'static str, hour: u32, minute: u32) -> PostSlot {
    PostSlot { region, hour, minute }
}

/// Slots for a platform, best first. Video number N of a shop that day uses slot N (wraps around).
const TIKTOK_SLOTS: &[PostSlot] = &[s("USA (EST)", 12, 30), s("UK (GMT)", 19, 30), s("USA (EST)", 19, 30)];
const INSTAGRAM_SLOTS: &[PostSlot] = &[s("USA (EST)", 12, 0), s("UK (GMT)", 19, 0), s("USA (EST)", 20, 0)];
const FACEBOOK_SLOTS: &[PostSlot] = &[s("USA (EST)", 12, 30), s("UK (GMT)", 12, 0), s("USA (EST)", 19, 0)];
const YOUTUBE_SLOTS: &[PostSlot] = &[s("USA (EST)", 14, 0), s("USA (EST)", 19, 0), s("UK (GMT)", 16, 0)];
const PINTEREST_SLOTS: &[PostSlot] = &[s("USA (EST)", 20, 0), s("USA (EST)", 14, 0), s("UK (GMT)", 20, 0)];
const BLUESKY_SLOTS: &[PostSlot] = &[s("USA (EST)", 11, 0), s("USA (EST)", 18, 0), s("UK (GMT)", 18, 0)];
const DEFAULT_SLOTS: &[PostSlot] = &[s("USA (EST)", 12, 30), s("UK (GMT)", 19, 30)];

pub fn platform_slots(platform: &str) -> &'static [PostSlot] {
    match platform {
        // Evenings win on TikTok (6-11 PM); 12:30 ET still reaches UK/EU evening.
        "tiktok" => TIKTOK_SLOTS,
        // Reels: 11 AM-1 PM and 7-9 PM local; 12 PM ET catches US + Europe.
        "instagram" => INSTAGRAM_SLOTS,
        // Facebook Reels: weekday late morning/midday, plus evenings.
        "facebook" => FACEBOOK_SLOTS,
        // Shorts: afternoon/evening; 2 PM ET = 7 PM UK = 8 PM CET.
        "youtube" => YOUTUBE_SLOTS,
        // Pinterest: evenings (US-heavy). Least-sourced of the five.
        "pinterest" => PINTEREST_SLOTS,
        // Bluesky: mostly US users, active late morning and early evening ET.
        "bluesky" => BLUESKY_SLOTS,
        _ => DEFAULT_SLOTS,
    }
}

fn nth_sunday(year: i32, month: u32, n: u32) -> chrono::NaiveDate {
    use chrono::Datelike;
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    let to_sunday = (7 - first.weekday().num_days_from_sunday()) % 7;
    first + chrono::Duration::days((to_sunday + 7 * (n - 1)) as i64)
}

fn last_sunday(year: i32, month: u32) -> chrono::NaiveDate {
    use chrono::Datelike;
    let next_first = if month == 12 {
        chrono::NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        chrono::NaiveDate::from_ymd_opt(year, month + 1, 1)
    }
    .unwrap();
    let last = next_first - chrono::Duration::days(1);
    last - chrono::Duration::days(last.weekday().num_days_from_sunday() as i64)
}

/// Hours from UTC for a region at a UTC instant, with summer time.
/// USA: 2nd Sun March 07:00 UTC -> 1st Sun Nov 06:00 UTC. UK/EU: last Sun March 01:00 UTC -> last Sun Oct 01:00 UTC.
pub fn region_offset_hours(region: &str, at: chrono::DateTime<chrono::Utc>) -> i64 {
    use chrono::Datelike;
    let y = at.year();
    let ts = |d: chrono::NaiveDate, h: u32| d.and_hms_opt(h, 0, 0).unwrap().and_utc();
    match region {
        "UK (GMT)" | "Europe (CET)" => {
            let dst = at >= ts(last_sunday(y, 3), 1) && at < ts(last_sunday(y, 10), 1);
            let base = if region == "UK (GMT)" { 0 } else { 1 };
            base + dst as i64
        }
        _ => {
            let dst = at >= ts(nth_sunday(y, 3, 2), 7) && at < ts(nth_sunday(y, 11, 1), 6);
            if dst { -4 } else { -5 }
        }
    }
}

/// The UTC moment when it is `hour:minute` on `date` in `region`.
pub fn local_to_utc(date: chrono::NaiveDate, hour: u32, minute: u32, region: &str) -> chrono::DateTime<chrono::Utc> {
    let naive = date.and_hms_opt(hour, minute, 0).unwrap().and_utc();
    let guess = naive - chrono::Duration::hours(region_offset_hours(region, naive));
    naive - chrono::Duration::hours(region_offset_hours(region, guess))
}

/// Next time slot `slot` of `platform` that is at least 10 minutes away.
/// `shop_offset_min` keeps the two shops from posting in the same minute.
pub fn next_platform_slot(
    now: chrono::DateTime<chrono::Utc>,
    platform: &str,
    slot: u32,
    shop_offset_min: u32,
) -> chrono::DateTime<chrono::Utc> {
    let slots = platform_slots(platform);
    let sl = slots[slot as usize % slots.len()];
    let earliest = now + chrono::Duration::minutes(10);
    let today = now.date_naive();
    (-1..=2)
        .map(|d| today + chrono::Duration::days(d))
        .map(|d| local_to_utc(d, sl.hour, sl.minute, sl.region) + chrono::Duration::minutes(shop_offset_min.min(59) as i64))
        .find(|t| *t >= earliest)
        .unwrap_or(earliest)
}

// -----------------------------------------------------------------------------
// Publish Job Storage
// -----------------------------------------------------------------------------

pub fn publish_dir() -> std::io::Result<std::path::PathBuf> {
    let dir = project_root()?.join("data").join("publish");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

// -----------------------------------------------------------------------------
// New Phase 9+ Storage Directories
// -----------------------------------------------------------------------------

pub fn save_publish_jobs(jobs: &[PublishJob]) -> std::io::Result<()> {
    crate::store::upsert("publish", jobs, |j| j.id.clone())
}

/// Jobs created today OR due today (a job scheduled yesterday for tonight still counts).
pub fn load_publish_jobs_today() -> std::io::Result<Vec<PublishJob>> {
    let all: Vec<PublishJob> = crate::store::load_all("publish")?;
    Ok(all
        .into_iter()
        .filter(|j| crate::store::is_today(&j.created_at) || crate::store::is_today(&j.scheduled_time_utc))
        .collect())
}

/// Every publish job still waiting to be posted, from ANY day.
pub fn load_open_publish_jobs() -> std::io::Result<Vec<PublishJob>> {
    let all: Vec<PublishJob> = crate::store::load_all("publish")?;
    Ok(all.into_iter().filter(|j| j.status == "scheduled").collect())
}

pub fn publish_count_today() -> std::io::Result<u32> {
    let jobs = load_publish_jobs_today()?;
    Ok(jobs.iter().filter(|j| j.status == "posted" || j.status == "manual").count() as u32)
}

// -----------------------------------------------------------------------------
// Shop Asset Quarantine — keeps beauty and parent gear assets strictly separated
// -----------------------------------------------------------------------------

/// Resolve the assets directory for a given shop. Assets NEVER leave this folder.
pub fn shop_assets_dir(shop: &str) -> std::io::Result<std::path::PathBuf> {
    let safe = if shop == "parent" { "parent" } else { "beauty" };
    let dir = project_root()?.join("data").join("assets").join(safe);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Forget history older than `days` days (open posts are never removed).
pub fn prune_history(days: i64) {
    let old = |t: &str| crate::store::older_than_days(t, days);
    let a = crate::store::retain::<VideoConcept, _>("concepts", |c| !old(&c.created_at)).unwrap_or(0);
    let b = crate::store::retain::<VideoJob, _>("videos", |v| {
        if old(&v.created_at) {
            let _ = fs::remove_file(&v.output_path); // the finished mp4 goes too
            false
        } else {
            true
        }
    })
    .unwrap_or(0);
    let c = crate::store::retain::<PublishJob, _>("publish", |j| j.status == "scheduled" || !old(&j.created_at)).unwrap_or(0);
    if a + b + c > 0 {
        crate::logger::info(&format!("store: forgot {} old concept(s), {} video(s), {} post(s)", a, b, c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2026, 11, 22, h, m, 0).unwrap()
    }

    #[test]
    fn slot_is_always_in_the_future() {
        for region in ["USA (EST)", "UK (GMT)", "Europe (CET)"] {
            for hour in 0..24 {
                for slot in 0..3 {
                    let now = at(hour, 30);
                    let t = next_slot_from(now, region, slot, 0);
                    assert!(t >= now + chrono::Duration::minutes(10), "{region} h{hour} s{slot}: {t}");
                    assert!(t <= now + chrono::Duration::days(1) + chrono::Duration::minutes(10));
                }
            }
        }
    }

    #[test]
    fn dst_offsets_are_right() {
        let d = |m, day, h| chrono::Utc.with_ymd_and_hms(2026, m, day, h, 0, 0).unwrap();
        // winter
        assert_eq!(region_offset_hours("USA (EST)", d(1, 15, 12)), -5);
        assert_eq!(region_offset_hours("UK (GMT)", d(1, 15, 12)), 0);
        assert_eq!(region_offset_hours("Europe (CET)", d(1, 15, 12)), 1);
        // summer
        assert_eq!(region_offset_hours("USA (EST)", d(7, 15, 12)), -4);
        assert_eq!(region_offset_hours("UK (GMT)", d(7, 15, 12)), 1);
        assert_eq!(region_offset_hours("Europe (CET)", d(7, 15, 12)), 2);
        // 2026: US starts Mar 8, EU Mar 29; US ends Nov 1, EU Oct 25 -> weeks where they differ
        assert_eq!(region_offset_hours("USA (EST)", d(3, 10, 12)), -4);
        assert_eq!(region_offset_hours("UK (GMT)", d(3, 10, 12)), 0);
        assert_eq!(region_offset_hours("UK (GMT)", d(10, 30, 12)), 0);
        assert_eq!(region_offset_hours("USA (EST)", d(10, 30, 12)), -4);
    }

    #[test]
    fn overlap_slot_hits_all_three_regions_in_the_afternoon_evening() {
        // Winter: 12:30 ET -> 17:30 UTC; summer: 12:30 EDT -> 16:30 UTC.
        assert_eq!(next_platform_slot(at(2, 0), "tiktok", 0, 0), at(17, 30));
        let summer = chrono::Utc.with_ymd_and_hms(2026, 7, 10, 2, 0, 0).unwrap();
        assert_eq!(next_platform_slot(summer, "tiktok", 0, 0), chrono::Utc.with_ymd_and_hms(2026, 7, 10, 16, 30, 0).unwrap());
        // second shop +30 min; 4th video wraps to the first slot
        assert_eq!(next_platform_slot(at(2, 0), "tiktok", 0, 30), at(18, 0));
        assert_eq!(next_platform_slot(at(2, 0), "tiktok", 3, 0), at(17, 30));
    }

    #[test]
    fn platform_slots_are_always_in_the_future_and_within_a_day() {
        for p in ["tiktok", "instagram", "facebook", "youtube", "pinterest"] {
            for hour in 0..24 {
                for slot in 0..4 {
                    let now = at(hour, 15);
                    let t = next_platform_slot(now, p, slot, 30);
                    assert!(t >= now + chrono::Duration::minutes(10), "{p} h{hour} s{slot}: {t}");
                    assert!(t <= now + chrono::Duration::days(1) + chrono::Duration::minutes(10), "{p} h{hour} s{slot}: {t}");
                }
            }
        }
    }

    #[test]
    fn evening_hours_are_right() {
        // 02:00 UTC: US evening (01:00 UTC) already passed -> tomorrow; UK 20:00 is still today.
        assert_eq!(next_slot_from(at(2, 0), "USA (EST)", 0, 0), chrono::Utc.with_ymd_and_hms(2026, 11, 23, 1, 0, 0).unwrap());
        assert_eq!(next_slot_from(at(2, 0), "UK (GMT)", 0, 0), at(20, 0));
        // second video of the day posts earlier in the evening, and the 2nd shop 30 min later
        assert_eq!(next_slot_from(at(2, 0), "UK (GMT)", 1, 0), at(18, 0));
        assert_eq!(next_slot_from(at(2, 0), "UK (GMT)", 0, 30), at(20, 30));
    }
}

#[cfg(test)]
mod active_shop_tests {
    use super::*;
    #[test]
    fn beauty_only_by_default_and_parent_on_request() {
        let ids = |l: &str| active_shops_from(l).iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids(""), vec!["beauty"]);
        assert_eq!(ids("beauty, parent"), vec!["beauty", "parent"]);
        assert_eq!(ids("parent"), vec!["parent"]);
    }
}
