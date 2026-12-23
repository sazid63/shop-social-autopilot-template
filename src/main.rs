#![allow(dead_code, unused_imports)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// ============================================================================
// Social Media Automation — Rust command-line engine
//
//   research (Gemini) -> video (ffmpeg) -> schedule -> post (GitHub post-due / laptop post-extras)
//
// Modules:
//   store / models      saved data (safe JSON files, update-by-id)
//   research            daily video ideas for both shops
//   video               builds real 1080x1920 mp4 files
//   publish             schedules posts and delivers them
//   scheduler           the automatic engine (real-clock timers, back-off)
//   pipeline            run / pause / full cycle (one copy, used by everyone)
//   telegram            your private remote control (+ manual-post delivery)
//   runtime / logger    shared async runtime, log file
// ============================================================================

mod bing;
mod google_search;
mod growth;
mod more_platforms;
mod hf_space;
mod hf_store;
mod catalog;
mod comfy;
mod competitors;
mod digest;
mod checks;
mod beauty_yt;
mod cloud_post;
mod hooks;
mod hosting;
mod key_rotation;
mod keywords;
mod logger;
mod models;
mod music;
mod oauth;
mod pack;
mod performance;
mod pipeline;
mod platforms;
mod publish;
mod research;
mod runtime;
mod scheduler;
mod stock;
mod secrets;
mod shortform;
mod shortvisuals;
mod slots;
mod store;
mod telegram;
mod video;
mod voice;

use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

use crate::models::QuotaInfo;
use crate::scheduler::SchedulerState;

// -----------------------------------------------------------------------------
// Application state
// -----------------------------------------------------------------------------

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct AppState {
    /// Mirror of `scheduler.running` for the dashboard. Change it only through
    /// `pipeline::set_running`.
    pub online: bool,
    pub queue: Vec<QueueItem>,
    pub system: SystemStats,
    pub telegram: TelegramStatus,
    pub quotas: Vec<QuotaInfo>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    pub label: String,
    pub status: String, // complete, failed, processing
    pub meta: String,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct SystemStats {
    pub ram_mb: u64,
    pub cpu_pct: f32,
    pub uptime: String,
    pub videos_today: u32,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct TelegramStatus {
    pub online: bool,
    pub last_command: Option<String>,
    pub last_notification: Option<String>,
}

/// Everything shared between the dashboard, the scheduler and Telegram.
#[derive(Clone)]
pub struct PipelineState {
    pub inner: Arc<Mutex<AppState>>,
    pub research: Arc<Mutex<research::ResearchState>>,
    pub video: Arc<Mutex<video::VideoGenerationState>>,
    pub publish: Arc<Mutex<publish::PublishState>>,
    pub telegram: Arc<Mutex<telegram::TelegramBotState>>,
    pub scheduler: Arc<Mutex<SchedulerState>>,
}

impl PipelineState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(AppState::default())),
            research: Arc::new(Mutex::new(research::ResearchState::new())),
            video: Arc::new(Mutex::new(video::VideoGenerationState::new())),
            publish: Arc::new(Mutex::new(publish::PublishState::new())),
            telegram: Arc::new(Mutex::new(telegram::TelegramBotState::new())),
            scheduler: Arc::new(Mutex::new(SchedulerState::new())),
        }
    }
}

// -----------------------------------------------------------------------------
// Start-up
// -----------------------------------------------------------------------------

/// Headless mode for testing and scripting:  social-media-automation.exe --cli research|video|schedule|publish|cycle|status
fn run_cli(cmd: &str) {
    let state = PipelineState::new();
    let extra: Vec<String> = std::env::args().skip(3).collect();
    let show = |what: &str, r: Result<String, String>| match r {
        Ok(m) => println!("[{}] OK  {}", what, m),
        Err(e) => println!("[{}] ERR {}", what, e),
    };
    // Same, but a failure ends the program with exit code 1 so GitHub marks the step failed.
    let show_strict = |what: &str, r: Result<String, String>| match r {
        Ok(m) => println!("[{}] OK  {}", what, m),
        Err(e) => {
            println!("[{}] ERR {}", what, e);
            std::process::exit(1);
        }
    };
    match cmd {
        "research" => show("research", research::research_daily_inner(&state).map(|c| {
            c.iter().map(|x| format!("
   - [{}] {} | hook: {}", x.shop, x.title, x.hook)).collect::<String>()
        })),
        "make-music" => show("make-music", music::make_all(60.0).map(|files| {
            files.iter().map(|f| format!("
   - {}", f.display())).collect::<String>()
        })),
        "make-packs" => {
            // Laptop: script + AI pictures for today's concepts -> B2 packs/.
            show("make-packs", models::load_concepts_for_today().map_err(|e| e.to_string()).and_then(|c| {
                runtime::block_on(pack::make_packs(&c))
            }).map(|t| t.iter().map(|x| format!("
   - {}", x)).collect::<String>()))
        }
        "test-pack" => {
            // Laptop: fresh script (not saved) -> one pack in B2, for testing the GitHub side.
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            show("test-pack", research::research_preview(shop).and_then(|list| {
                let c: Vec<_> = list.into_iter().take(1).collect();
                runtime::block_on(pack::make_packs(&c))
            }).map(|t| t.join(", ")))
        }
        "store-sync" => {
            // One-time repair: copy the newest slot states / post records from B2 into Hugging Face.
            show_strict("store-sync", runtime::block_on(async {
                let b2 = hosting::B2::from_env().ok_or("storage keys missing")?;
                hosting::store_sync(&runtime::http_client(), &b2).await
            }));
        }
        "b2-get" => {
            // Download one B2 file: --cli b2-get videos/<id>.mp4 out.mp4   (key "list" lists videos/)
            let key = extra.first().cloned().unwrap_or_default();
            let out = extra.get(1).cloned().unwrap_or_else(|| "b2-file".into());
            show("b2-get", runtime::block_on(async {
                let b2 = hosting::B2::from_env().ok_or("B2 keys missing")?;
                let c = runtime::http_client();
                if out == "--delete" {
                    return hosting::b2_delete(&c, &b2, &key).await.map(|n| format!("deleted {} version(s) of {}", n, key));
                }
                if key == "list" {
                    // Optional prefix: --cli b2-get list schedule/
                    let prefix = if extra.len() > 1 { out.as_str() } else { "videos/" };
                    return hosting::b2_list(&c, &b2, prefix).await.map(|v| v.join("
   "));
                }
                let bytes = hosting::b2_get(&c, &b2, &key).await?;
                std::fs::write(&out, &bytes).map_err(|e| e.to_string())?;
                Ok(format!("{} bytes -> {}", bytes.len(), out))
            }))
        }
        "store-cleanup" => {
            // Delete old finished videos from the stores: --cli store-cleanup [days] [--apply]
            // Default 7 days. Without --apply nothing is deleted: it only lists what would go.
            let apply = extra.iter().any(|a| a == "--apply");
            let days: i64 = extra.iter().find_map(|a| a.parse().ok()).unwrap_or(7);
            show("store-cleanup", runtime::block_on(async {
                let b2 = hosting::B2::from_env().ok_or("no store keys (B2 or Hugging Face)")?;
                let c = runtime::http_client();
                let v = hosting::cleanup_store(&c, &b2, days, apply).await?;
                Ok(format!("{} ({} days){}", if apply { "applied" } else { "dry run, nothing deleted" }, days, if v.is_empty() { ": nothing old enough".to_string() } else { format!("\n   {}", v.join("\n   ")) }))
            }))
        }
        "add-platforms" => {
            // Add missing platforms (e.g. YouTube) to today's schedules.
            // --cli add-platforms [video_id]   (that video's new posts go out right away)
            show("add-platforms", runtime::block_on(cloud_post::add_missing_platforms(extra.first().map(|s| s.as_str()))).map(|v| {
                if v.is_empty() { "nothing missing".to_string() } else { v.join("\n   ") }
            }))
        }
        "reschedule-now" => {
            // Test: --cli reschedule-now [start_minutes] [step_minutes]
            let a: i64 = extra.first().and_then(|s| s.parse().ok()).unwrap_or(3);
            let s: i64 = extra.get(1).and_then(|s| s.parse().ok()).unwrap_or(2);
            show("reschedule-now", runtime::block_on(cloud_post::reschedule_now(a, s)).map(|v| v.join("\n   ")))
        }
        "packs-pending" => {
            // Prints just the number of packs waiting for a video (used by the GitHub workflow).
            match runtime::block_on(pack::pending_count()) {
                Ok(n) => { println!("{}", n); return; }
                Err(e) => { eprintln!("{}", e); std::process::exit(1); }
            }
        }
        "kaggle-jobs" => {
            // GitHub zimage: write the waiting packs' picture prompts to a JSON file for Kaggle.
            let out = extra.first().cloned().unwrap_or_else(|| "kaggle-jobs.json".into());
            match runtime::block_on(pack::kaggle_jobs(std::path::Path::new(&out))) {
                Ok(n) => { println!("{}", n); return; }
                Err(e) => { eprintln!("{}", e); std::process::exit(1); }
            }
        }
        "kaggle-store" => {
            // GitHub zimage: upload the pictures Kaggle drew (dir/<id>/<name>) and write plan.json.
            let dir = extra.first().cloned().unwrap_or_else(|| "kout/out".into());
            let r = runtime::block_on(pack::kaggle_store(std::path::Path::new(&dir)));
            let bad = r.as_ref().map(|l| l.iter().any(|x| x.contains("left for stock"))).unwrap_or(true);
            show("kaggle-store", r.map(|l| l.iter().map(|x| format!("
   - {}", x)).collect::<String>()));
            if bad { std::process::exit(1); }
        }
        "validate-youtube" => {
            let Some(folder) = extra.first() else { eprintln!("campaign folder required"); std::process::exit(2) };
            match runtime::block_on(cloud_post::validate_youtube_campaign(std::path::Path::new(folder))) {
                Ok(message) => println!("{}", message),
                Err(e) => { eprintln!("campaign validation failed: {}", e); std::process::exit(1) }
            }
        }
        "queue-campaign" => {
            let Some(folder) = extra.first() else { eprintln!("campaign folder required"); std::process::exit(2) };
            match runtime::block_on(cloud_post::queue_campaign(std::path::Path::new(folder))) {
                Ok(message) => println!("{}", message),
                Err(e) => { eprintln!("campaign queue failed: {}", e); std::process::exit(1) }
            }
        }
        // repost-failed <shop> <platform> [days]  - owner-asked catch-up of posts that failed
        "repost-failed" => {
            let (Some(shop), Some(plat)) = (extra.first(), extra.get(1)) else {
                println!("use: repost-failed <beauty|parent> <platform> [days, default 5]");
                return;
            };
            let days: i64 = extra.get(2).and_then(|d| d.parse().ok()).unwrap_or(5);
            show("repost-failed", runtime::block_on(cloud_post::repost_failed(shop, plat, days)).map(|l| l.join("\n   ")))
        }
        "post-beauty-youtube" => {
            match runtime::block_on(cloud_post::post_beauty_youtube()) {
                Ok(lines) => { let problems = lines.iter().any(|line| line.starts_with("PROBLEMS:")); for line in lines { println!("{}", line); } if problems { std::process::exit(1); } },
                Err(e) => { eprintln!("Beauty YouTube posting failed: {}", e); std::process::exit(1) }
            }
        }
        "post-due" => {
            // GitHub: post everything due (B2 schedule/ -> posted/). PUBLISH_MODE=dry = pretend.
            show("post-due", runtime::block_on(cloud_post::post_due()).map(|l| {
                if l.is_empty() { " nothing due".to_string() } else { l.iter().map(|x| format!("
   - {}", x)).collect() }
            }))
        }
        "tiktok-batch" => {
            // tiktok-batch [shop] [days]: save recent videos + TikTok captions to media/metricool/<shop>.
            let shop = extra.first().cloned().unwrap_or_else(|| "beauty".into());
            let days: i64 = extra.get(1).and_then(|d| d.parse().ok()).unwrap_or(7);
            let out = models::project_root().unwrap_or_default().join("data").join("metricool").join(&shop);
            show("tiktok-batch", runtime::block_on(cloud_post::tiktok_batch(&shop, days, &out)).map(|l| {
                if l.is_empty() { " nothing new".to_string() } else { l.iter().map(|x| format!("\n   - {}", x)).collect() }
            }))
        }
        "store-copy" => {
            // store-copy <prefix> [skip-existing]: copy every Backblaze file under <prefix> to the Hugging Face store.
            let prefix = extra.first().cloned().unwrap_or_default();
            show("store-copy", runtime::block_on(async {
                let b2 = hosting::B2::b2_only_from_env().ok_or("B2 keys missing")?;
                let hf = hf_store::HfStore::from_env().ok_or("HF_STORE_REPO / HF_TOKEN missing")?;
                let c = runtime::http_client();
                let have: std::collections::BTreeSet<String> = hf_store::list(&c, &hf, &prefix).await?.into_iter().collect();
                let (mut n, mut bad) = (0, Vec::new());
                let keys: Vec<String> = hosting::b2_list(&c, &b2, &prefix).await?.into_iter().filter(|k| !have.contains(k)).collect();
                for (i, k) in keys.iter().enumerate() {
                    // B2 downloads sometimes fail with "error sending request" ; retry up to 3 times.
                    let mut got = Err(String::new());
                    for attempt in 0..3u64 {
                        got = hosting::b2_get(&c, &b2, k).await;
                        if got.is_ok() { break; }
                        tokio::time::sleep(std::time::Duration::from_secs(3 * (attempt + 1))).await;
                    }
                    match got {
                        Ok(b) => match hf_store::put(&c, &hf, b, k).await {
                            Ok(()) => n += 1,
                            Err(e) => {
                                bad.push(format!("{}: {}", k, e));
                                // HF allows 128 commits per hour: stop instead of failing every file;
                                // the hourly re-run skips what is already copied.
                                if e.contains("429") {
                                    bad.push(format!("stopped at HF rate limit, {} file(s) left for the next run", keys.len() - i - 1));
                                    break;
                                }
                            }
                        },
                        Err(e) => bad.push(format!("{}: {}", k, e)),
                    }
                }
                if bad.is_empty() { Ok(format!(" copied {} file(s) under {}", n, prefix)) } else { Err(format!("copied {}, failed {}: {}", n, bad.len(), bad.join("; "))) }
            }))
        }
        "store-test" => {
            // store-test <video.mp4>: put / list / get / public link / delete on the current store.
            let video = extra.first().cloned().unwrap_or_default();
            show("store-test", runtime::block_on(async {
                let b2 = hosting::B2::from_env().ok_or("store keys missing")?;
                let c = runtime::http_client();
                hosting::b2_put_bytes(&c, &b2, b"{\"ok\":1}".to_vec(), "test/a.json", "application/json").await?;
                let bytes = std::fs::read(&video).map_err(|e| e.to_string())?;
                let n = bytes.len();
                hosting::b2_put_bytes(&c, &b2, bytes, "test/v.mp4", "video/mp4").await?;
                let list = hosting::b2_list(&c, &b2, "test/").await?;
                let a = hosting::b2_get(&c, &b2, "test/a.json").await?;
                let v = hosting::b2_get(&c, &b2, "test/v.mp4").await?;
                let link = hosting::b2_signed_link_for(&c, &b2, "test/v.mp4", 3600).await?;
                let public = reqwest::Client::new().get(&link).send().await.map_err(|e| e.to_string())?;
                let pub_len = public.bytes().await.map_err(|e| e.to_string())?.len();
                let d1 = hosting::b2_delete(&c, &b2, "test/a.json").await?;
                let d2 = hosting::b2_delete(&c, &b2, "test/v.mp4").await?;
                Ok(format!(" list {:?}; json {} bytes; video {}/{} bytes; public link gives {} bytes; deleted {}+{}", list, a.len(), v.len(), n, pub_len, d1, d2))
            }))
        }
        "post-extras" => {
            // Laptop: post due videos to Telegram, Mastodon, Pixelfed, Tumblr, Dailymotion.
            show("post-extras", runtime::block_on(cloud_post::post_extras()).map(|l| {
                if l.is_empty() { " nothing due".to_string() } else { l.iter().map(|x| format!("
   - {}", x)).collect() }
            }))
        }
        "fill-slots" => {
            // Make the loop videos this machine should make now: `fill-slots laptop` or `fill-slots github`.
            let role = extra.first().and_then(|s| slots::Role::parse(s));
            let Some(role) = role else {
                println!("[fill-slots] ERR say which machine: fill-slots laptop | fill-slots github | fill-slots kaggle");
                std::process::exit(2);
            };
            let r = runtime::block_on(slots::fill(role));
            let failed = r.as_ref().map(|l| l.iter().any(|x| x.starts_with("PROBLEMS"))).unwrap_or(true);
            show("fill-slots", r.map(|l| l.iter().map(|x| format!("
   - {}", x)).collect::<String>()));
            if failed { std::process::exit(1); }
        }
        "slots-todo" => {
            // Prints how many loop videos `fill-slots <role>` would make now (0 = nothing to do).
            // On any error it prints 1, so the workflow still sets up and tries.
            let role = extra.first().and_then(|s| slots::Role::parse(s)).unwrap_or(slots::Role::Github);
            match runtime::block_on(slots::todo(role)) {
                Ok(n) => println!("{}", n),
                Err(e) => { eprintln!("[slots-todo] {}", e); println!("1"); }
            }
        }
        "slots" => {
            // Owner view: which loop videos exist for yesterday / today / tomorrow.
            show("slots", runtime::block_on(slots::status()).map(|l| l.iter().map(|x| format!("
   - {}", x)).collect::<String>()));
        }
        "post-stats" => {
            // Dashboard: one tab-separated line per posted/ record (shop, platform, status, time).
            // Finished records never change, so they are cached in data/posted-cache and only new
            // ones are downloaded (keeps storage downloads tiny). "posting"/"retry" are re-read.
            show("post-stats", runtime::block_on(async {
                let c = runtime::http_client();
                let (records, fetched, failed) = performance::load_posted(&c, 300).await?;
                let g = |v: &serde_json::Value, f: &str| v.get(f).and_then(|x| x.as_str()).unwrap_or("").replace(['\t', '\n'], " ");
                let lines: Vec<String> = records.iter().map(|v| format!("{}\t{}\t{}\t{}", g(v, "shop"), g(v, "platform"), g(v, "status"), g(v, "updated_at"))).collect();
                Ok::<String, String>(format!(" {} records ({} new, {} failed)\n{}", records.len(), fetched, failed, lines.join("\n")))
            }));
        }
        "performance" => {
            // Free post stats from the official APIs (replaces paid Porter-style reports):
            // --cli performance [days=7] [--telegram]
            let days: i64 = extra.iter().find_map(|s| s.parse().ok()).unwrap_or(7);
            let send = extra.iter().any(|s| s == "--telegram");
            show_strict("performance", runtime::block_on(async {
                let c = runtime::http_client();
                let text = performance::report(&c, days).await?;
                if send {
                    telegram::report(&c, &text).await;
                }
                Ok::<String, String>(format!("\n{}", text))
            }));
        }
        "learn" => {
            // Feedback loop: refresh what our own posts teach research (at most once a day).
            show_strict("learn", runtime::block_on(async {
                let c = runtime::http_client();
                performance::learn(&c).await.map(|t| format!("
{}", t))
            }));
        }
        "digest" => {
            // One short status message (Telegram every 6 h): --cli digest [hours=6] [--telegram]
            let hours: i64 = extra.iter().find_map(|s| s.parse().ok()).unwrap_or(6);
            let send = extra.iter().any(|s| s == "--telegram");
            show_strict("digest", runtime::block_on(async {
                let c = runtime::http_client();
                digest::run(&c, hours, send).await.map(|t| format!("
{}", t))
            }));
        }
        "growth-status" => {
            // Lines for the dashboard GROWTH page (cached 10 min).
            match runtime::block_on(async { growth::status(&runtime::http_client()).await }) {
                Ok(t) => println!("{}", t),
                Err(e) => println!("digest	could not build: {}", e),
            }
        }
        "search-submit" => {
            // Send every sitemap page to Bing (free, 100 links a day per site) and ask Google to
            // re-read the sitemap: --cli search-submit [shop|all]
            let which = extra.first().cloned().unwrap_or_else(|| "all".into());
            show_strict("search-submit", runtime::block_on(async {
                let c = runtime::http_client();
                let mut lines = Vec::new();
                let mut failed = Vec::new();
                for s in models::active_shops().into_iter().filter(|s| which == "all" || s.id == which) {
                    match bing::submit_sitemap(&c, s.id).await {
                        Ok(t) => lines.push(t),
                        Err(e) => failed.push(format!("{}: Bing: {}", s.id, e)),
                    }
                    match google_search::submit_sitemap(&c, s.id).await {
                        Ok(t) => lines.push(t),
                        // Not logged in to Google yet = expected, not an alert.
                        Err(e) if e.contains("not logged in") => lines.push(format!("{}: Google skipped ({})", s.id, e)),
                        Err(e) => failed.push(format!("{}: {}", s.id, e)),
                    }
                }
                if !failed.is_empty() {
                    telegram::alert(&c, &format!("search-submit failed: {}", failed.join("; "))).await;
                    return Err(failed.join("; "));
                }
                Ok::<String, String>(lines.join("; "))
            }));
        }
        "render-packs" => {
            // GitHub: render every finished pack that has no video yet (max 4 per run).
            let limit = extra.first().and_then(|s| s.parse().ok()).unwrap_or(4);
            show("render-packs", runtime::block_on(pack::render_packs(limit)).map(|t| {
                t.iter().map(|x| format!("
   - {}", x)).collect::<String>()
            }))
        }
        "sample-video" => {
            // Ask the AI for scripts (not saved) and render the first one as a test video.
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            show("sample-video", research::research_preview(shop).and_then(|list| {
                let c = list.into_iter().next().ok_or("no script")?;
                video::sample_video(&c).map(|p| format!("{} -> {}", c.title, p.display()))
            }))
        }
        "comfy-test" => {
            // Make one AI picture: --cli comfy-test beauty "woman applying moisturizer"
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty").to_string();
            let subject = extra.get(1).cloned().unwrap_or_else(|| "young woman gently applying moisturizer to her cheek".into());
            let out = models::project_root().unwrap_or_default().join("data").join("samples").join(format!("comfy-{}.png", shop));
            let client = runtime::http_client();
            let r = runtime::block_on(async {
                comfy::ensure_running(&client).await?;
                // COMFY_TEST_COUNT pictures in a row checks that model swapping is stable.
                let n: usize = std::env::var("COMFY_TEST_COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
                let mut times = Vec::new();
                for i in 0..n {
                    let t = std::time::Instant::now();
                    let o = if i == 0 { out.clone() } else { out.with_file_name(format!("comfy-{}-{}.png", shop, i)) };
                    comfy::make_picture(&client, &comfy::photo_prompt(&subject, &shop), fastrand::u64(1..1_000_000), &o).await?;
                    times.push(t.elapsed().as_secs());
                }
                Ok::<String, String>(format!("{} (seconds each: {:?})", out.display(), times))
            });
            comfy::stop();
            show("comfy-test", r);
        }
        "gsc-report" => {
            // Google Search Console: query | page | views | clicks | rank. --cli gsc-report beauty 90
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty").to_string();
            let days: i64 = extra.get(1).and_then(|d| d.parse().ok()).unwrap_or(90);
            let client = runtime::http_client();
            match runtime::block_on(google_search::query_page_report(&client, &shop, days)) {
                Ok(list) => println!("[gsc-report] {} rows\n{}", list.len(), list.join("\n")),
                Err(e) => println!("[gsc-report] failed: {}", e),
            }
        }
        "keywords" => {
            // Real search phrases for a shop: --cli keywords parent
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty").to_string();
            let client = runtime::http_client();
            let labels: Vec<String> = extra.iter().skip(1).cloned().collect();
            let list = runtime::block_on(keywords::suggestions(&client, &shop, &labels));
            println!("[keywords] {} phrases for {}:
{}", list.len(), shop, list.join("
"));
        }
        "competitor-hooks" => {
            // Competitors' fastest-growing Shorts: --cli competitor-hooks beauty
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty").to_string();
            let client = runtime::http_client();
            let list = runtime::block_on(async {
                let _ = hooks::top_shorts(&client, &shop).await; // finds competitor channels
                competitors::top(&client, &shop).await
            });
            println!("[competitor-hooks] {} Shorts for {}:", list.len(), shop);
            for s in &list {
                println!("  {:>7}/day  {:<28}  {}", s.per_day, s.channel.chars().take(28).collect::<String>(), s.title);
            }
        }
        "wan-test" => {
            // Turn a picture into a Wan 2.2 moving clip: --cli wan-test <picture.png> "what moves"
            let root = models::project_root().unwrap_or_default();
            let pic = extra.first().map(std::path::PathBuf::from).unwrap_or_else(|| root.join("data").join("samples").join("comfy-parent.png"));
            let subject = extra.get(1).cloned().unwrap_or_else(|| "a toddler climbing a wooden ladder".into());
            let out = root.join("data").join("samples").join("wan-test.mp4");
            let client = runtime::http_client();
            let r = runtime::block_on(async {
                if !comfy::wan_installed() {
                    return Err("Wan 2.2 model files are missing (see comfy.rs wan_names)".to_string());
                }
                comfy::ensure_running(&client).await?;
                let t = std::time::Instant::now();
                comfy::make_motion(&client, &pic, &subject, fastrand::u64(1..1_000_000), &out).await?;
                Ok::<String, String>(format!("{} in {} s", out.display(), t.elapsed().as_secs()))
            });
            comfy::stop();
            show("wan-test", r);
        }
        "research-preview" => {
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            match research::research_preview(shop) {
                Ok(list) => println!("{}", serde_json::to_string_pretty(&list).unwrap_or_default()),
                Err(e) => println!("[research-preview] ERR {}", e),
            }
        }
        "shortform-preview" => {
            // The Instagram + TikTok scripts for the first idea (nothing is rendered, uploaded or posted).
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            match research::research_preview(shop).and_then(|list| list.into_iter().next().ok_or_else(|| "no script".to_string())) {
                Ok(c) => {
                    let client = runtime::http_client();
                    let today = chrono::Utc::now().date_naive();
                    let list = runtime::block_on(shortform::run::make_variants(&client, &c, &[], today));
                    if list.is_empty() {
                        println!("[shortform-preview] no Instagram/TikTok versions (shop '{}' is off, or the AI answers failed the checks; see the log)", shop);
                    }
                    for sf in &list {
                        println!("{}", serde_json::to_string_pretty(sf).unwrap_or_default());
                    }
                }
                Err(e) => println!("[shortform-preview] ERR {}", e),
            }
        }
        "sample-short" => {
            // One test Reel/TikTok video for the first idea (not uploaded, not posted): sample-short beauty instagram
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            let platform = extra.get(1).map(|s| s.to_lowercase()).unwrap_or_default();
            if !shortform::SHORT_PLATFORMS.contains(&platform.as_str()) {
                println!("[sample-short] usage: sample-short <shop> <instagram|tiktok>");
            } else {
                let r = research::research_preview(shop).and_then(|list| {
                    let c = list.into_iter().next().ok_or_else(|| "no script".to_string())?;
                    let client = runtime::http_client();
                    let today = chrono::Utc::now().date_naive();
                    runtime::block_on(async {
                        let list = shortform::run::make_variants(&client, &c, &[], today).await;
                        let sf = list.into_iter().find(|s| s.platform == platform).ok_or_else(|| format!("no {} version was written (see the log)", platform))?;
                        let p = video::make_short_video(&client, &c, &sf).await?;
                        Ok::<String, String>(format!("{} ({}, {}) -> {}", c.title, sf.format, sf.hook_pattern, p.display()))
                    })
                });
                show("sample-short", r);
            }
        }
        "video" => show("video", video::generate_videos_daily_inner(&state).map(|j| {
            j.iter().map(|x| format!("
   - {} {} {} {:?}", x.status, x.source.name(), x.output_path, x.error)).collect::<String>()
        })),
        "schedule" => show("schedule", publish::schedule_today_inner(&state).map(|j| {
            j.iter().map(|x| format!("
   - {} {} @ {}", x.shop, x.platform.name(), x.scheduled_time_utc)).collect::<String>()
        })),
        "publish" => show("publish", publish::publish_due_inner(&state).map(|j| {
            j.iter().map(|x| format!("
   - {} {} {} {:?}", x.platform.name(), x.status, x.delivered_via.clone().unwrap_or_default(), x.error)).collect::<String>()
        })),
        "cycle" => show("cycle", pipeline::run_full_cycle(&state).map(|v| v.to_string())),
        "status" => println!(
            "concepts={} videos={} open_posts={} ffmpeg={:?}",
            models::concept_count_today().unwrap_or(0),
            models::ready_video_count_today().unwrap_or(0),
            models::load_open_publish_jobs().map(|j| j.len()).unwrap_or(0),
            video::find_ffmpeg()
        ),
        "check-keys" => {
            let client = runtime::http_client();
            let rows = runtime::block_on(checks::run_all(&client));
            println!("{}", checks::render(&rows));
        }
        "telegram-find-chat" => {
            let client = runtime::http_client();
            match runtime::block_on(telegram::find_chats(&client)) {
                Ok(list) if list.is_empty() => println!("No messages yet. Open your configured Telegram bot in Telegram, press Start, then run this again."),
                Ok(list) => {
                    println!("Chats that wrote to the bot (your TELEGRAM_CHAT_ID is the number):");
                    for l in list { println!("  {}", l); }
                }
                Err(e) => println!("[telegram-find-chat] ERR {}", e),
            }
        }
        "login" => show("login", oauth::login(extra.first().map(|s| s.as_str()).unwrap_or(""), extra.get(1).map(|s| s.as_str()).unwrap_or("beauty"))),
        "pinterest-boards" => {
            let client = runtime::http_client();
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            match runtime::block_on(platforms::pinterest_boards(&client, shop)) {
                Ok(list) if list.is_empty() => println!("No boards found. Create a board on Pinterest first."),
                Ok(list) => {
                    println!("Boards of {} (copy the id into PINTEREST_BOARD_ID_{}):", shop, shop.to_uppercase());
                    for (id, name) in list { println!("  {}  {}", id, name); }
                }
                Err(e) => println!("[pinterest-boards] ERR {}", e),
            }
        }
        // platform-post <platform> <shop> <video_job_id> "<title>" [page path] ["desc"] ["tag1,tag2"]
        // Posts one B2 video to any platform now (testing and catch-up). Prints OK/ERR/NOT SET UP.
        "platform-post" => {
            let client = runtime::http_client();
            let (Some(plat), Some(shop), Some(vid), Some(title)) = (extra.first(), extra.get(1), extra.get(2), extra.get(3)) else {
                println!("use: platform-post <platform> <shop> <video_job_id> \"<title>\" [page path] [\"desc\"] [\"tag1,tag2\"]");
                return;
            };
            let p = match plat.as_str() {
                "telegram" => models::Platform::Telegram, "mastodon" => models::Platform::Mastodon,
                "pixelfed" => models::Platform::Pixelfed, "tumblr" => models::Platform::Tumblr,
                "dailymotion" => models::Platform::Dailymotion, "threads" => models::Platform::Threads,
                "bluesky" => models::Platform::Bluesky, _ => { println!("unknown platform"); return; }
            };
            let tags: Vec<String> = extra.get(6).map(|t| t.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
            let mut job = models::PublishJob::new(vid, shop, p, title, extra.get(5).map(|s| s.as_str()).unwrap_or(""), tags, &chrono::Utc::now().to_rfc3339());
            job.target_path = extra.get(4).cloned().unwrap_or_default();
            let caption = publish::caption_for(&job, plat);
            let link = publish::link_for(&job, plat);
            let tmp = std::env::temp_dir().join(format!("pp-{vid}.mp4"));
            let got = runtime::block_on(async {
                let b2 = hosting::B2::from_env().ok_or("B2 keys missing".to_string())?;
                let key = format!("videos/{vid}.mp4");
                let bytes = hosting::b2_get(&client, &b2, &key).await?;
                std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
                hosting::b2_signed_link_for(&client, &b2, &key, 3600).await
            });
            let url = match got { Ok(u) => u, Err(e) => { println!("[platform-post] ERR video: {e}"); return; } };
            let out = runtime::block_on(platforms::post(&client, plat, &job, &tmp, &caption, &link, Some(&url)));
            let _ = std::fs::remove_file(&tmp);
            match out {
                platforms::Outcome::Posted(id) => println!("[platform-post] OK {}", id),
                platforms::Outcome::NotConfigured(e) => println!("[platform-post] NOT SET UP {}", e),
                platforms::Outcome::Retry(e) | platforms::Outcome::Failed(e) | platforms::Outcome::CheckByHand(e) => println!("[platform-post] ERR {}", e),
            }
        }
        // threads-post <shop> <video_job_id> "<title>" [page path]  - posts one B2 video to Threads now (for testing)
        "threads-post" => {
            let client = runtime::http_client();
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("parent");
            let (Some(vid), Some(title)) = (extra.get(1), extra.get(2)) else {
                println!("use: threads-post <beauty|parent> <video_job_id> \"<title>\" [page path]");
                return;
            };
            let mut job = models::PublishJob::new(vid, shop, models::Platform::Threads, title, "", vec![], &chrono::Utc::now().to_rfc3339());
            job.target_path = extra.get(3).cloned().unwrap_or_default();
            let caption = publish::caption_for(&job, "threads");
            let link = publish::link_for(&job, "threads");
            let url = runtime::block_on(async {
                let b2 = hosting::B2::from_env().ok_or("B2 keys missing".to_string())?;
                hosting::b2_signed_link_for(&client, &b2, &format!("videos/{vid}.mp4"), 3600).await
            });
            let Ok(url) = url else { println!("[threads-post] ERR no video link"); return; };
            match runtime::block_on(platforms::post(&client, "threads", &job, std::path::Path::new(""), &caption, &link, Some(&url))) {
                platforms::Outcome::Posted(id) => println!("[threads-post] OK {}", id),
                platforms::Outcome::NotConfigured(e) => println!("[threads-post] NOT SET UP {}", e),
                platforms::Outcome::Retry(e) | platforms::Outcome::Failed(e) | platforms::Outcome::CheckByHand(e) => println!("[threads-post] ERR {}", e),
            }
        }
        // bluesky-post <shop> <video.mp4> "<title>" [page path]  - posts one video now (for testing)
        "bluesky-post" => {
            let client = runtime::http_client();
            let shop = extra.first().map(|s| s.as_str()).unwrap_or("beauty");
            let (Some(video), Some(title)) = (extra.get(1), extra.get(2)) else {
                println!("use: bluesky-post <beauty|parent> <video.mp4> \"<title>\" [page path]");
                return;
            };
            let mut job = models::PublishJob::new("manual", shop, models::Platform::Bluesky, title, "", vec![], &chrono::Utc::now().to_rfc3339());
            job.target_path = extra.get(3).cloned().unwrap_or_default();
            let caption = publish::caption_for(&job, "bluesky");
            let link = publish::link_for(&job, "bluesky");
            match runtime::block_on(platforms::post(&client, "bluesky", &job, std::path::Path::new(video), &caption, &link, None)) {
                platforms::Outcome::Posted(id) => println!("[bluesky-post] OK {}", id),
                platforms::Outcome::NotConfigured(e) => println!("[bluesky-post] NOT SET UP {}", e),
                platforms::Outcome::Retry(e) | platforms::Outcome::Failed(e) | platforms::Outcome::CheckByHand(e) => println!("[bluesky-post] ERR {}", e),
            }
        }
        "expire-stale" => show("expire-stale", publish::expire_stale_jobs().map(|n| format!("{} post(s) expired", n))),
        other => println!("unknown command '{}'. Use: research video schedule publish cycle status check-keys telegram-find-chat login pinterest-boards expire-stale post-due post-extras fill-slots slots learn performance digest store-sync shortform-preview sample-short", other),
    }
}

fn main() {
    secrets::load();
    if std::env::var("SMA_GENERATE_WEBHOOK_SECRET").as_deref() == Ok("1") && secrets::ensure_webhook_secret() {
        logger::info("created SMA_WEBHOOK_SECRET in secrets.env");
    }
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--cli" {
        run_cli(&args[2]);
        return;
    }

    eprintln!("Usage: social-media-automation --cli <command>");
    eprintln!("Available commands: research, video, schedule, publish, cycle, status, check-keys, etc.");
    std::process::exit(1);
}
