// performance.rs - free replacement for paid social reports (Porter, Supermetrics):
// reads how our own posts did straight from the official APIs with keys we already have.
//   YouTube  : views, likes, comments (YOUTUBE_API_KEY, 1 quota unit per 50 videos)
//   Facebook : video views (FB_PAGE_TOKEN_<SHOP>)
//   Instagram: likes, comments; views too when the token has instagram_manage_insights
//   Bluesky  : likes, reposts, replies (public API, no key)
// Post ids come from the posted/ records in storage (cached in data/posted-cache).
// Result: a short text report (CLI / Telegram) + data/performance/latest.json.

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PostPerf {
    pub shop: String,
    pub platform: String,
    pub post_id: String,
    pub posted_at: String,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub comments: Option<u64>,
    pub link: String,
    /// The made video this post belongs to (posted/ record), to learn which hooks work.
    #[serde(default)]
    pub video_id: String,
    /// Instagram only: saves, shares and reach (insights; None when the token cannot read them).
    #[serde(default)]
    pub saves: Option<u64>,
    #[serde(default)]
    pub shares: Option<u64>,
    #[serde(default)]
    pub reach: Option<u64>,
    /// Short-form format of the post (job.short_format); "" = the shared video.
    #[serde(default)]
    pub format: String,
    /// Post title, for the Instagram shares + saves report.
    #[serde(default)]
    pub title: String,
}

/// posted/ records, refreshed from storage when its keys are set (finished ones cached locally).
/// Returns (records, downloaded now, failed downloads).
pub async fn load_posted(client: &Client, max_new: usize) -> Result<(Vec<serde_json::Value>, usize, usize), String> {
    let dir = std::path::Path::new("data").join("posted-cache");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (mut out, mut fetched, mut failed) = (Vec::new(), 0, 0);
    match crate::hosting::B2::from_env() {
        Some(b2) => {
            let keys = crate::hosting::b2_list(client, &b2, "posted/").await?;
            for k in &keys {
                let p = dir.join(k.trim_start_matches("posted/").replace(['/', '\\'], "_"));
                let bytes = match std::fs::read(&p) {
                    Ok(b) => b,
                    Err(_) => {
                        if fetched >= max_new {
                            continue;
                        }
                        match crate::hosting::b2_get(client, &b2, k).await {
                            Ok(b) => {
                                fetched += 1;
                                b
                            }
                            Err(_) => {
                                failed += 1;
                                continue;
                            }
                        }
                    }
                };
                let v: serde_json::Value = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let st = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
                if !matches!(st, "posting" | "retry") && !p.exists() {
                    let _ = std::fs::write(&p, &bytes);
                }
                out.push(v);
            }
        }
        None => {
            // No storage keys (e.g. offline): use what is cached.
            for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
                if let Ok(v) = std::fs::read(e.path()).map(|b| serde_json::from_slice::<serde_json::Value>(&b)) {
                    if let Ok(v) = v {
                        out.push(v);
                    }
                }
            }
        }
    }
    Ok((out, fetched, failed))
}

/// Pure helper (tested): posted records of the last `days` days we can measure.
pub fn pick(records: &[serde_json::Value], days: i64, now: chrono::DateTime<chrono::Utc>) -> Vec<PostPerf> {
    let g = |v: &serde_json::Value, f: &str| v.get(f).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let mut out = Vec::new();
    for v in records {
        let platform = g(v, "platform");
        let id = g(v, "post_id");
        if g(v, "status") != "posted" || id.is_empty() || id.starts_with("dry") || !matches!(platform.as_str(), "youtube" | "facebook" | "instagram" | "bluesky") {
            continue;
        }
        let at = g(v, "updated_at");
        let fresh = chrono::DateTime::parse_from_rfc3339(&at).map(|t| now.signed_duration_since(t) <= chrono::Duration::days(days)).unwrap_or(false);
        if !fresh {
            continue;
        }
        let link = match platform.as_str() {
            "youtube" => format!("https://youtube.com/shorts/{}", id),
            "facebook" => format!("https://www.facebook.com/reel/{}", id),
            "bluesky" => id.clone(),
            _ => String::new(),
        };
        out.push(PostPerf { shop: g(v, "shop"), platform, post_id: id, posted_at: at, link, video_id: g(v, "video_id"), format: g(v, "short_format"), title: g(v, "title"), ..Default::default() });
    }
    out
}

fn num(v: &serde_json::Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// Pure helper (tested): (views, reach, saved, shares) from an Instagram /insights answer.
/// Also works for the old views-only answer. Each item is {"name":..,"values":[{"value":N}]}
/// or {"name":..,"total_value":{"value":N}}.
pub fn parse_ig_insights(v: &serde_json::Value) -> (Option<u64>, Option<u64>, Option<u64>, Option<u64>) {
    let (mut views, mut reach, mut saved, mut shares) = (None, None, None, None);
    for item in v.get("data").and_then(|d| d.as_array()).map(|a| a.as_slice()).unwrap_or(&[]) {
        let val = item.pointer("/values/0/value").or_else(|| item.pointer("/total_value/value")).and_then(num);
        match item.get("name").and_then(|n| n.as_str()).unwrap_or("") {
            "views" => views = val,
            "reach" => reach = val,
            "saved" => saved = val,
            "shares" => shares = val,
            _ => {}
        }
    }
    (views, reach, saved, shares)
}

async fn get_json(client: &Client, url: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, String> {
    let r = client.get(url).query(query).timeout(Duration::from_secs(20)).send().await.map_err(|e| e.without_url().to_string())?;
    let status = r.status();
    let v: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        let msg = v.pointer("/error/message").and_then(|m| m.as_str()).unwrap_or("").chars().take(120).collect::<String>();
        return Err(format!("HTTP {} {}", status.as_u16(), msg));
    }
    Ok(v)
}

async fn fill_youtube(client: &Client, posts: &mut [PostPerf]) -> Result<(), String> {
    let key = std::env::var("YOUTUBE_API_KEY").map_err(|_| "YOUTUBE_API_KEY missing".to_string())?;
    let idx: Vec<usize> = posts.iter().enumerate().filter(|(_, p)| p.platform == "youtube").map(|(i, _)| i).collect();
    for chunk in idx.chunks(50) {
        let ids = chunk.iter().map(|&i| posts[i].post_id.clone()).collect::<Vec<_>>().join(",");
        // One failing chunk must not hide the others (those posts show as "could not be read").
        let v = match get_json(client, "https://www.googleapis.com/youtube/v3/videos", &[("part", "statistics"), ("id", &ids), ("key", &key)]).await {
            Ok(v) => v,
            Err(e) => {
                crate::logger::warn(&format!("performance: YouTube stats chunk failed: {}", e));
                continue;
            }
        };
        let mut stats: HashMap<String, serde_json::Value> = HashMap::new();
        for it in v.get("items").and_then(|a| a.as_array()).cloned().unwrap_or_default() {
            if let (Some(id), Some(s)) = (it.get("id").and_then(|x| x.as_str()), it.get("statistics")) {
                stats.insert(id.to_string(), s.clone());
            }
        }
        for &i in chunk {
            if let Some(s) = stats.get(&posts[i].post_id) {
                posts[i].views = s.get("viewCount").and_then(num);
                posts[i].likes = s.get("likeCount").and_then(num);
                posts[i].comments = s.get("commentCount").and_then(num);
            }
        }
    }
    Ok(())
}

fn page_token(shop: &str) -> Option<String> {
    std::env::var(format!("FB_PAGE_TOKEN_{}", shop.to_uppercase())).ok().filter(|t| !t.trim().is_empty())
}

async fn fill_meta(client: &Client, p: &mut PostPerf) -> Result<(), String> {
    let token = page_token(&p.shop).ok_or("page token missing")?;
    let base = format!("https://graph.facebook.com/v21.0/{}", p.post_id);
    if p.platform == "facebook" {
        let v = match get_json(client, &base, &[("fields", "views,likes.summary(true).limit(0),comments.summary(true).limit(0)"), ("access_token", &token)]).await {
            Ok(v) => v,
            Err(first) => get_json(client, &base, &[("fields", "views"), ("access_token", &token)]).await.map_err(|_| first)?,
        };
        p.views = v.get("views").and_then(num);
        p.likes = v.pointer("/likes/summary/total_count").and_then(num);
        p.comments = v.pointer("/comments/summary/total_count").and_then(num);
    } else {
        let v = get_json(client, &base, &[("fields", "like_count,comments_count,permalink"), ("access_token", &token)]).await?;
        p.likes = v.get("like_count").and_then(num);
        p.comments = v.get("comments_count").and_then(num);
        if let Some(l) = v.get("permalink").and_then(|x| x.as_str()) {
            p.link = l.to_string();
        }
        // Views, saves, shares and reach need the instagram_manage_insights permission; fine to miss.
        // If the API refuses one of the newer metrics, fall back to the old views-only call.
        let insights = format!("{}/insights", base);
        let got = match get_json(client, &insights, &[("metric", "views,reach,saved,shares"), ("access_token", &token)]).await {
            Ok(v) => Some(v),
            Err(_) => get_json(client, &insights, &[("metric", "views"), ("access_token", &token)]).await.ok(),
        };
        if let Some(v) = got {
            let (views, reach, saved, shares) = parse_ig_insights(&v);
            p.views = views;
            p.reach = reach;
            p.saves = saved;
            p.shares = shares;
        }
    }
    Ok(())
}

/// Pure helper (tested): "https://bsky.app/profile/<handle>/post/<rkey>" -> (handle, rkey).
pub fn bsky_parts(url: &str) -> Option<(String, String)> {
    let rest = url.split("/profile/").nth(1)?;
    let mut it = rest.split("/post/");
    let handle = it.next()?.trim_matches('/').to_string();
    let rkey = it.next()?.trim_matches('/').to_string();
    if handle.is_empty() || rkey.is_empty() { None } else { Some((handle, rkey)) }
}

async fn fill_bluesky(client: &Client, posts: &mut [PostPerf]) -> Result<(), String> {
    let mut dids: HashMap<String, String> = HashMap::new();
    let mut first_err: Option<String> = None;
    for p in posts.iter_mut().filter(|p| p.platform == "bluesky") {
        let Some((handle, rkey)) = bsky_parts(&p.post_id) else { continue };
        if !dids.contains_key(&handle) {
            let v = get_json(client, "https://public.api.bsky.app/xrpc/com.atproto.identity.resolveHandle", &[("handle", &handle)]).await;
            dids.insert(handle.clone(), v.ok().and_then(|v| v.get("did").and_then(|d| d.as_str()).map(String::from)).unwrap_or_default());
        }
        if dids[&handle].is_empty() {
            first_err.get_or_insert(format!("could not find {}", handle));
            continue;
        }
        let uri = format!("at://{}/app.bsky.feed.post/{}", dids[&handle], rkey);
        let v = match get_json(client, "https://public.api.bsky.app/xrpc/app.bsky.feed.getPosts", &[("uris", &uri)]).await {
            Ok(v) => v,
            Err(e) => {
                first_err.get_or_insert(e);
                continue;
            }
        };
        if let Some(post) = v.pointer("/posts/0") {
            p.likes = post.get("likeCount").and_then(num);
            p.comments = post.get("replyCount").and_then(num);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Pure helper (tested): the text report.
pub fn summary(posts: &[PostPerf], days: i64, notes: &[String]) -> String {
    // (posts, views, likes, comments, posts whose numbers were read, posts with a view count)
    let mut groups: Vec<((String, String), (usize, u64, u64, u64, usize, usize))> = Vec::new();
    for p in posts {
        let k = (p.shop.clone(), p.platform.clone());
        let pos = match groups.iter().position(|(g, _)| *g == k) {
            Some(i) => i,
            None => {
                groups.push((k, (0, 0, 0, 0, 0, 0)));
                groups.len() - 1
            }
        };
        let t = &mut groups[pos].1;
        t.0 += 1;
        t.1 += p.views.unwrap_or(0);
        t.2 += p.likes.unwrap_or(0);
        t.3 += p.comments.unwrap_or(0);
        if p.views.is_some() || p.likes.is_some() || p.comments.is_some() {
            t.4 += 1;
        }
        if p.views.is_some() {
            t.5 += 1;
        }
    }
    groups.sort_by(|a, b| a.0.cmp(&b.0));
    let mut s = format!("Our posts, last {} days (views / likes / comments):\n", days);
    for ((shop, platform), (n, v, l, c, read, with_views)) in &groups {
        let views = if *with_views == 0 { "n/a views".to_string() } else { format!("{} views", v) };
        let missing = if read < n { format!(" ({} of {} could not be read)", n - read, n) } else { String::new() };
        s.push_str(&format!("- {} {}: {} posts, {}, {} likes, {} comments{}\n", shop, platform, n, views, l, c, missing));
    }
    let mut best: Vec<&PostPerf> = posts.iter().filter(|p| p.views.unwrap_or(0) > 0).collect();
    best.sort_by(|a, b| b.views.cmp(&a.views));
    if !best.is_empty() {
        s.push_str("Top posts:\n");
        for p in best.iter().take(5) {
            s.push_str(&format!("- {} views  {} {}  {}\n", p.views.unwrap_or(0), p.shop, p.platform, p.link));
        }
    }
    for n in notes {
        s.push_str(&format!("(note: {})\n", n));
    }
    s
}

/// Pure (tested): Facebook views per Reel, split by when the Reel went out, to judge the
/// 10 Dec 2026 changes (AI label moved to the end of captions; loop "a" Facebook post moved
/// from ~16:05 to ~01:05 UTC). Posts from 11 Dec (UTC) on have both changes.
/// Slots by UTC hour: 12-20 = old afternoon, 21-23 = loop b evening, 0-3 = new loop a evening.
pub fn facebook_slot_report(posts: &[PostPerf]) -> String {
    let change = chrono::DateTime::parse_from_rfc3339("2026-12-11T00:00:00+00:00").unwrap();
    // (shop, period, slot) -> (posts with a view count, total views)
    let mut rows: Vec<((String, &str, &str), (u64, u64))> = Vec::new();
    for p in posts.iter().filter(|p| p.platform == "facebook") {
        let (Some(v), Ok(at)) = (p.views, chrono::DateTime::parse_from_rfc3339(&p.posted_at)) else { continue };
        use chrono::Timelike;
        let h = at.with_timezone(&chrono::Utc).hour();
        let slot = match h {
            12..=20 => "afternoon 12-20 UTC",
            21..=23 => "evening 21-23 UTC",
            0..=3 => "late evening 00-03 UTC",
            _ => "other hours",
        };
        let period = if at < change { "before 11 Dec" } else { "from 11 Dec" };
        let key = (p.shop.clone(), period, slot);
        match rows.iter_mut().find(|(k, _)| *k == key) {
            Some((_, t)) => { t.0 += 1; t.1 += v; }
            None => rows.push((key, (1, v))),
        }
    }
    if rows.is_empty() {
        return String::new();
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut s = String::from("Facebook views per Reel by posting time (10 Dec changes: caption order + loop a moved to ~01:05 UTC):\n");
    for ((shop, period, slot), (n, v)) in &rows {
        s.push_str(&format!("- {} {} {}: {} Reels, {} views avg\n", shop, period, slot, n, v / n));
    }
    s
}

// ---------------------------------------------------------------------------
// Short-form (Instagram Reels, TikTok): shares + saves matter more than views.
// All helpers below are pure (no network) so they are tested.

/// (saves + shares) per 1,000 views; None when there are no views.
pub fn share_save_rate(views: u64, saves: u64, shares: u64) -> Option<f32> {
    if views == 0 {
        return None;
    }
    Some(((saves + shares) as f64 * 1000.0 / views as f64) as f32)
}

/// Rate of one Instagram post that has a view count and at least one of saves/shares.
fn post_rate(p: &PostPerf) -> Option<f32> {
    if p.platform != "instagram" || (p.saves.is_none() && p.shares.is_none()) {
        return None;
    }
    share_save_rate(p.views?, p.saves.unwrap_or(0), p.shares.unwrap_or(0))
}

fn format_label(f: &str) -> &str {
    if f.trim().is_empty() { "shared video" } else { f }
}

fn post_name(p: &PostPerf) -> String {
    let t = if !p.title.trim().is_empty() {
        p.title.trim().to_string()
    } else if !p.link.is_empty() {
        p.link.clone()
    } else {
        p.post_id.clone()
    };
    if t.chars().count() > 60 { format!("{}...", t.chars().take(57).collect::<String>()) } else { t }
}

/// Measured Instagram Reels with their rate, best first (ties: more views first).
fn measured_reels(posts: &[PostPerf]) -> Vec<(&PostPerf, f32)> {
    let mut v: Vec<(&PostPerf, f32)> = posts.iter().filter_map(|p| post_rate(p).map(|r| (p, r))).collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(b.0.views.cmp(&a.0.views)));
    v
}

/// Pure helper (tested): the `n` best Instagram Reels by shares + saves per 1,000 views.
pub fn top_reels(posts: &[PostPerf], n: usize) -> Vec<(&PostPerf, f32)> {
    measured_reels(posts).into_iter().take(n).collect()
}

/// Pure helper (tested): average rate per format ("" = shared video), best first.
pub fn format_averages(posts: &[PostPerf]) -> Vec<(String, f32, usize)> {
    let mut g: Vec<(String, f32, usize)> = Vec::new();
    for (p, r) in measured_reels(posts) {
        match g.iter_mut().find(|x| x.0 == p.format) {
            Some(x) => { x.1 += r; x.2 += 1; }
            None => g.push((p.format.clone(), r, 1)),
        }
    }
    let mut g: Vec<(String, f32, usize)> = g.into_iter().map(|(f, t, n)| (f, t / n as f32, n)).collect();
    g.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    g
}

pub fn median(mut v: Vec<u64>) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2 })
}

/// Pure helper (tested): Instagram posts whose views are at least 10x the median views of
/// the last 20 Instagram posts (needs 5+ posts with a view count). Returns (median, posts).
pub fn ten_x_posts(posts: &[PostPerf]) -> Option<(u64, Vec<&PostPerf>)> {
    let mut ig: Vec<&PostPerf> = posts.iter().filter(|p| p.platform == "instagram" && p.views.is_some()).collect();
    if ig.len() < 5 {
        return None;
    }
    let when = |p: &PostPerf| chrono::DateTime::parse_from_rfc3339(&p.posted_at).map(|t| t.with_timezone(&chrono::Utc)).unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
    ig.sort_by_key(|p| std::cmp::Reverse(when(p)));
    let med = median(ig.iter().take(20).map(|p| p.views.unwrap_or(0)).collect())?;
    if med == 0 {
        return None;
    }
    let mut hits: Vec<&PostPerf> = ig.into_iter().filter(|p| p.views.unwrap_or(0) >= med * 10).collect();
    hits.sort_by(|a, b| b.views.cmp(&a.views));
    Some((med, hits))
}

/// Pure helper (tested): the Instagram sections of the report ("" when there are no Instagram posts).
pub fn instagram_report(posts: &[PostPerf]) -> String {
    if !posts.iter().any(|p| p.platform == "instagram") {
        return String::new();
    }
    let rows = measured_reels(posts);
    let mut s = String::from("Instagram: shares + saves per 1,000 views\n");
    if rows.is_empty() {
        s.push_str("- no saves/shares numbers yet (the token needs instagram_manage_insights; new posts need ~2 days)\n");
    } else {
        for (p, r) in &rows {
            s.push_str(&format!("- {}: {} views, {} saves, {} shares, {:.1} per 1,000 [{}]\n", post_name(p), p.views.unwrap_or(0), p.saves.unwrap_or(0), p.shares.unwrap_or(0), r, format_label(&p.format)));
        }
        let avg: Vec<String> = format_averages(posts).iter().map(|(f, r, n)| format!("{} {:.1} ({} Reels)", format_label(f), r, n)).collect();
        s.push_str(&format!("Average per format: {}\n", avg.join(", ")));
        s.push_str("\nPin these 3 Reels\n");
        for (p, r) in top_reels(posts, 3) {
            s.push_str(&format!("- {} ({:.1} per 1,000, {} views)\n", post_name(p), r, p.views.unwrap_or(0)));
        }
    }
    if let Some((med, hits)) = ten_x_posts(posts) {
        if !hits.is_empty() {
            s.push_str(&format!("\nRepeat with a new product (10x)\n(views at least 10x the median of {})\n", med));
            for p in hits {
                s.push_str(&format!("- {}: {} views, format {}\n", post_name(p), p.views.unwrap_or(0), format_label(&p.format)));
            }
        }
    }
    s
}

/// One hand-entered TikTok video (data/tiktok_stats.json).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct TikTokRow {
    pub title: String,
    pub date: String,
    pub views: u64,
    pub likes: u64,
    pub saves: u64,
    pub shares: u64,
}

fn pct(part: u64, whole: u64) -> f32 {
    (part as f64 * 100.0 / whole as f64) as f32
}

/// Pure helper (tested): videos worth a follow-up = 1% or more of viewers saved it.
pub fn tiktok_follow_ups(rows: &[TikTokRow]) -> Vec<&TikTokRow> {
    rows.iter().filter(|r| r.views > 0 && r.saves * 100 >= r.views).collect()
}

fn band(v: f32, lo: f32, hi: f32) -> &'static str {
    if v < lo { "below" } else if v > hi { "above" } else { "in range" }
}

/// Pure helper (tested): the "TikTok (hand-entered)" section.
pub fn tiktok_report(rows: &[TikTokRow]) -> String {
    let mut s = String::from("TikTok (hand-entered)\n");
    let with_views: Vec<&TikTokRow> = rows.iter().filter(|r| r.views > 0).collect();
    if with_views.is_empty() {
        s.push_str("- no rows with views yet\n");
        return s;
    }
    s.push_str("(good organic videos: likes 4-10%, saves 1-4%)\n");
    for r in &with_views {
        let (l, sv) = (pct(r.likes, r.views), pct(r.saves, r.views));
        let paid = if l < 1.0 { "; under 1% likes, probably paid views, do not copy" } else { "" };
        s.push_str(&format!("- {} {}: {} views, likes {:.1}% ({}), saves {:.1}% ({}){}\n", r.title, r.date, r.views, l, band(l, 4.0, 10.0), sv, band(sv, 1.0, 4.0), paid));
    }
    let ups = tiktok_follow_ups(rows);
    if !ups.is_empty() {
        s.push_str("Make a follow-up (saves 1% or more)\n");
        for r in ups {
            s.push_str(&format!("- {} (saves {:.1}%)\n", r.title, pct(r.saves, r.views)));
        }
    }
    s
}

fn tiktok_path() -> std::path::PathBuf {
    crate::models::project_root().unwrap_or_else(|_| std::path::PathBuf::from(".")).join("data").join("tiktok_stats.json")
}

/// Ok(None) = no file yet.
fn tiktok_load() -> Result<Option<Vec<TikTokRow>>, String> {
    let path = tiktok_path();
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map(Some).map_err(|e| e.to_string())
}

fn tiktok_section() -> String {
    match tiktok_load() {
        Ok(Some(rows)) => tiktok_report(&rows),
        Ok(None) => "TikTok: add numbers to data/tiktok_stats.json (see tiktok_stats.example.json)\n".to_string(),
        Err(e) => format!("TikTok: data/tiktok_stats.json could not be read ({})\n", e),
    }
}

/// Instagram posts only carry the video id; the format and title are in the scheduled job
/// (schedule/<shop>/<day>/<video_id>.json). Best effort: needs storage keys, never fails the report.
async fn fill_instagram_formats(client: &Client, posts: &mut [PostPerf]) {
    let Some(b2) = crate::hosting::B2::from_env() else { return };
    let needs = |p: &PostPerf| p.platform == "instagram" && !p.video_id.is_empty() && (p.format.is_empty() || p.title.is_empty());
    let mut shops: Vec<String> = Vec::new();
    for p in posts.iter().filter(|p| needs(p)) {
        if !shops.contains(&p.shop) {
            shops.push(p.shop.clone());
        }
    }
    for shop in shops {
        let wanted: Vec<String> = posts.iter().filter(|p| needs(p) && p.shop == shop).map(|p| p.video_id.clone()).collect();
        let Ok(mut keys) = crate::hosting::b2_list(client, &b2, &format!("schedule/{}/", shop)).await else { continue };
        keys.sort();
        let mut found: HashMap<String, (String, String)> = HashMap::new();
        let mut fetched = 0;
        for k in keys.iter().rev() {
            let stem = k.rsplit('/').next().unwrap_or("").trim_end_matches(".json").to_string();
            if !wanted.contains(&stem) || found.contains_key(&stem) {
                continue;
            }
            if fetched >= 40 {
                break;
            }
            fetched += 1;
            let Ok(bytes) = crate::hosting::b2_get(client, &b2, k).await else { continue };
            let Ok(jobs) = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) else { continue };
            let Some(job) = jobs.iter().find(|j| j.get("platform").and_then(|x| x.as_str()).map(|s| s.eq_ignore_ascii_case("instagram")).unwrap_or(false)) else { continue };
            let g = |f: &str| job.get(f).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let title = if g("title").is_empty() { g("hook") } else { g("title") };
            found.insert(stem, (g("short_format"), title));
        }
        for p in posts.iter_mut().filter(|p| p.platform == "instagram" && p.shop == shop) {
            if let Some((f, t)) = found.get(&p.video_id) {
                if p.format.is_empty() {
                    p.format = f.clone();
                }
                if p.title.is_empty() {
                    p.title = t.clone();
                }
            }
        }
    }
}

/// Fetch stats for the last `days` days, save data/performance/latest.json, return the report.
pub async fn report(client: &Client, days: i64) -> Result<String, String> {
    let (records, _, _) = load_posted(client, 1500).await?;
    let mut posts = pick(&records, days, chrono::Utc::now());
    let mut notes = Vec::new();
    if let Err(e) = fill_youtube(client, &mut posts).await {
        notes.push(format!("YouTube: {}", e));
    }
    let mut meta_errors = 0;
    for p in posts.iter_mut().filter(|p| p.platform == "facebook" || p.platform == "instagram") {
        if let Err(e) = fill_meta(client, p).await {
            meta_errors += 1;
            if meta_errors == 1 {
                notes.push(format!("Facebook/Instagram: {}", e));
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if let Err(e) = fill_bluesky(client, &mut posts).await {
        notes.push(format!("Bluesky: {}", e));
    }
    fill_instagram_formats(client, &mut posts).await;
    let dir = std::path::Path::new("data").join("performance");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("latest.json"), serde_json::to_string_pretty(&posts).unwrap_or_default());
    save_lessons(client, &posts).await;
    let mut text = summary(&posts, days, &notes);
    let fb = facebook_slot_report(&posts);
    if !fb.is_empty() {
        text.push('\n');
        text.push_str(&fb);
    }
    let ig = instagram_report(&posts);
    if !ig.is_empty() {
        text.push('\n');
        text.push_str(&ig);
    }
    text.push('\n');
    text.push_str(&tiktok_section());
    Ok(text)
}

// ---------------------------------------------------------------------------
// Feedback loop: what our OWN posts teach the next video ideas.
// The report joins each post with its slot marker (title, hook, hook pattern, format),
// adds up views per video, and saves marketing/results-<shop>.json in storage.
// Research reads it before writing new ideas (research.rs), on GitHub and the laptop.

/// One made video and how it did on all platforms together.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct VideoResult {
    pub title: String,
    pub hook: String,
    pub pattern: String,
    pub format: String,
    pub views: u64,
    pub likes: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Lessons {
    pub shop: String,
    pub updated_at: String,
    pub videos: Vec<VideoResult>,
}

/// Pure helper (tested): add up each video's numbers. `styles` maps video id ->
/// (title, hook, pattern, format) from the slot markers. Posts without a style are skipped.
pub fn video_results(posts: &[PostPerf], shop: &str, styles: &HashMap<String, (String, String, String, String)>) -> Vec<VideoResult> {
    let mut out: Vec<(String, VideoResult)> = Vec::new();
    for p in posts.iter().filter(|p| p.shop == shop && !p.video_id.is_empty()) {
        let Some((title, hook, pattern, format)) = styles.get(&p.video_id) else { continue };
        let i = match out.iter().position(|(id, _)| *id == p.video_id) {
            Some(i) => i,
            None => {
                out.push((p.video_id.clone(), VideoResult { title: title.clone(), hook: hook.clone(), pattern: crate::research::pattern_key(pattern), format: format.clone(), ..Default::default() }));
                out.len() - 1
            }
        };
        out[i].1.views += p.views.unwrap_or(0);
        out[i].1.likes += p.likes.unwrap_or(0);
    }
    let mut v: Vec<VideoResult> = out.into_iter().map(|(_, r)| r).collect();
    v.sort_by(|a, b| b.views.cmp(&a.views).then(b.likes.cmp(&a.likes)));
    v
}

/// Pure helper (tested): average views per hook pattern (2+ videos only), best first.
pub fn pattern_averages(videos: &[VideoResult]) -> Vec<(String, u64, usize)> {
    let mut g: Vec<(String, u64, usize)> = Vec::new();
    for v in videos.iter().filter(|v| !v.pattern.is_empty()) {
        match g.iter_mut().find(|x| x.0 == v.pattern) {
            Some(x) => { x.1 += v.views; x.2 += 1; }
            None => g.push((v.pattern.clone(), v.views, 1)),
        }
    }
    let mut g: Vec<(String, u64, usize)> = g.into_iter().filter(|x| x.2 >= 2).map(|(p, t, n)| (p, t / n as u64, n)).collect();
    g.sort_by(|a, b| b.1.cmp(&a.1));
    g
}

/// Pure helper (tested): the prompt block research adds. Empty when there is too little data.
pub fn lessons_block(l: &Lessons) -> String {
    let measured: Vec<&VideoResult> = l.videos.iter().collect();
    if measured.len() < 3 || measured.iter().all(|v| v.views == 0) {
        return String::new();
    }
    let line = |v: &VideoResult| {
        let mut style = Vec::new();
        if !v.hook.is_empty() { style.push(format!("hook: \"{}\"", v.hook.replace('"', "'"))); }
        if !v.pattern.is_empty() { style.push(v.pattern.clone()); }
        if !v.format.is_empty() { style.push(v.format.clone()); }
        let style = if style.is_empty() { String::new() } else { format!(" ({})", style.join(", ")) };
        format!("- {} views: \"{}\"{}", v.views, v.title.replace('"', "'"), style)
    };
    let best: Vec<String> = measured.iter().take(3).map(|v| line(v)).collect();
    let worst: Vec<String> = measured.iter().rev().take(2).filter(|v| !best.contains(&line(v))).map(|v| line(v)).collect();
    let mut s = format!("\nOUR OWN RESULTS (our last {} videos, views on all platforms). Do MORE of what worked, avoid what flopped, but never repeat a title:\nWorked best:\n{}\n", measured.len(), best.join("\n"));
    if !worst.is_empty() {
        s.push_str(&format!("Did worst:\n{}\n", worst.join("\n")));
    }
    let avg = pattern_averages(&l.videos);
    if avg.len() >= 2 {
        let t: Vec<String> = avg.iter().map(|(p, a, n)| format!("{} ~{} views ({} videos)", p, a, n)).collect();
        s.push_str(&format!("Hook patterns by average views: {}. Lean towards the top one, still vary.\n", t.join(", ")));
    }
    s
}

fn lessons_key(shop: &str) -> String {
    format!("marketing/results-{}.json", shop)
}

/// Save each shop's lessons to storage (best effort: a failure only logs).
async fn save_lessons(client: &Client, posts: &[PostPerf]) {
    let Some(b2) = crate::hosting::B2::from_env() else { return };
    for shop in crate::models::active_shops() {
        let styles = crate::slots::recent_styles(client, &b2, shop.id, 60).await;
        // Posts under 2 days old have not had time to get views yet: leave them out.
        let now = chrono::Utc::now();
        let grown: Vec<PostPerf> = posts.iter().filter(|p| chrono::DateTime::parse_from_rfc3339(&p.posted_at).map(|t| now.signed_duration_since(t) >= chrono::Duration::hours(48)).unwrap_or(false)).cloned().collect();
        let videos = video_results(&grown, shop.id, &styles);
        if videos.is_empty() {
            continue;
        }
        let l = Lessons { shop: shop.id.to_string(), updated_at: chrono::Utc::now().to_rfc3339(), videos };
        let bytes = serde_json::to_vec_pretty(&l).unwrap_or_default();
        if let Err(e) = crate::hosting::b2_put_bytes(client, &b2, bytes, &lessons_key(shop.id), "application/json").await {
            crate::logger::warn(&format!("performance: could not save lessons for {}: {}", shop.id, e));
        }
    }
}

/// Saved lessons for a shop, if fresh (under 10 days old).
pub async fn load_lessons(client: &Client, shop: &str) -> Option<Lessons> {
    let b2 = crate::hosting::B2::from_env()?;
    let l: Lessons = serde_json::from_slice(&crate::hosting::b2_get(client, &b2, &lessons_key(shop)).await.ok()?).ok()?;
    let at = chrono::DateTime::parse_from_rfc3339(&l.updated_at).ok()?;
    if chrono::Utc::now().signed_duration_since(at) > chrono::Duration::days(10) {
        return None;
    }
    Some(l)
}

/// The block research adds to its prompt ("" when nothing useful is saved).
pub async fn prompt_block(client: &Client, shop: &str) -> String {
    load_lessons(client, shop).await.map(|l| lessons_block(&l)).unwrap_or_default()
}

/// `--cli learn`: refresh the lessons at most once a day (cheap; run before making videos).
pub async fn learn(client: &Client) -> Result<String, String> {
    // Without the stats keys every video would look like 0 views: refuse instead of saving that.
    if std::env::var("YOUTUBE_API_KEY").map(|v| v.trim().is_empty()).unwrap_or(true) {
        return Err("YOUTUBE_API_KEY missing, lessons not refreshed".into());
    }
    if let Some(l) = load_lessons(client, "beauty").await {
        if let Ok(at) = chrono::DateTime::parse_from_rfc3339(&l.updated_at) {
            if chrono::Utc::now().signed_duration_since(at) < chrono::Duration::hours(20) {
                return Ok(format!("lessons are fresh (saved {}), nothing to do", l.updated_at));
            }
        }
    }
    report(client, 14).await?;
    let mut s = String::from("lessons saved:\n");
    for shop in crate::models::active_shops() {
        let b = prompt_block(client, shop.id).await;
        s.push_str(&format!("{}: {}\n", shop.id, if b.is_empty() { "too little data yet".to_string() } else { b }));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facebook_views_split_by_slot_and_change_date() {
        let fb = |shop: &str, at: &str, views: Option<u64>| PostPerf { shop: shop.into(), platform: "facebook".into(), posted_at: at.into(), views, ..Default::default() };
        let posts = vec![
            fb("beauty", "2026-12-08T16:07:00+00:00", Some(20)),
            fb("beauty", "2026-12-09T16:07:00+00:00", Some(40)),
            fb("beauty", "2026-12-09T23:06:00+00:00", Some(150)),
            fb("beauty", "2026-12-12T01:06:00+00:00", Some(90)),
            fb("beauty", "2026-12-12T23:06:00+00:00", None), // no view count: left out
            PostPerf { platform: "youtube".into(), posted_at: "2026-12-12T01:06:00+00:00".into(), views: Some(999), ..Default::default() },
        ];
        let s = facebook_slot_report(&posts);
        assert!(s.contains("- beauty before 11 Dec afternoon 12-20 UTC: 2 Reels, 30 views avg"), "{s}");
        assert!(s.contains("- beauty before 11 Dec evening 21-23 UTC: 1 Reels, 150 views avg"), "{s}");
        assert!(s.contains("- beauty from 11 Dec late evening 00-03 UTC: 1 Reels, 90 views avg"), "{s}");
        assert!(!s.contains("999") && !s.contains("from 11 Dec evening"), "{s}");
        assert_eq!(facebook_slot_report(&[]), "");
    }

    #[test]
    fn picks_recent_posted_records_and_sums_them() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-03T00:00:00+00:00").unwrap().with_timezone(&chrono::Utc);
        let recs: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"shop":"beauty","platform":"youtube","status":"posted","post_id":"abc","updated_at":"2026-12-01T10:00:00+00:00"},
                {"shop":"beauty","platform":"youtube","status":"failed","post_id":"x","updated_at":"2026-12-01T10:00:00+00:00"},
                {"shop":"parent","platform":"facebook","status":"posted","post_id":"dry-1","updated_at":"2026-12-01T10:00:00+00:00"},
                {"shop":"beauty","platform":"tiktok","status":"posted","post_id":"t","updated_at":"2026-12-01T10:00:00+00:00"},
                {"shop":"parent","platform":"facebook","status":"posted","post_id":"old","updated_at":"2026-10-01T10:00:00+00:00"}]"#,
        )
        .unwrap();
        let mut p = pick(&recs, 7, now);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].link, "https://youtube.com/shorts/abc");
        p[0].views = Some(40);
        p[0].likes = Some(2);
        let s = summary(&p, 7, &["x".into()]);
        assert!(s.contains("beauty youtube: 1 posts, 40 views, 2 likes, 0 comments"));
        assert!(s.contains("Top posts:"));
        assert_eq!(
            bsky_parts("https://bsky.app/profile/a.bsky.social/post/3n3cu"),
            Some(("a.bsky.social".to_string(), "3n3cu".to_string()))
        );
        assert_eq!(bsky_parts("https://example.com"), None);
    }

    #[test]
    fn lessons_add_up_per_video_and_build_a_block() {
        let post = |vid: &str, views: u64| PostPerf { shop: "beauty".into(), video_id: vid.into(), views: Some(views), ..Default::default() };
        let posts = vec![post("a", 100), post("a", 50), post("b", 10), post("c", 300), post("d", 5), post("x", 999)];
        let mut st = HashMap::new();
        st.insert("a".to_string(), ("Title A".to_string(), "Stop!".to_string(), "Mistake / warning".to_string(), "list".to_string()));
        st.insert("b".to_string(), ("Title B".to_string(), "Hmm".to_string(), "question".to_string(), "demo".to_string()));
        st.insert("c".to_string(), ("Title C".to_string(), "Wow".to_string(), "mistake".to_string(), "list".to_string()));
        st.insert("d".to_string(), ("Title D".to_string(), "Eh".to_string(), "question".to_string(), "demo".to_string()));
        let v = video_results(&posts, "beauty", &st);
        assert_eq!(v.len(), 4); // "x" has no slot marker
        assert_eq!(v[0].title, "Title C");
        assert_eq!(v[1].views, 150);
        let avg = pattern_averages(&v);
        assert_eq!(avg[0].0, "mistake");
        let b = lessons_block(&Lessons { shop: "beauty".into(), updated_at: String::new(), videos: v });
        assert!(b.contains("Worked best") && b.contains("Title C") && b.contains("Did worst") && b.contains("Title D"));
        assert_eq!(lessons_block(&Lessons::default()), "");
    }

    fn ig(title: &str, format: &str, at: &str, views: u64, saves: u64, shares: u64) -> PostPerf {
        PostPerf { shop: "beauty".into(), platform: "instagram".into(), title: title.into(), format: format.into(), posted_at: at.into(), views: Some(views), saves: Some(saves), shares: Some(shares), ..Default::default() }
    }

    #[test]
    fn share_save_rate_per_1000_views() {
        assert_eq!(share_save_rate(0, 5, 5), None);
        assert_eq!(share_save_rate(1000, 10, 5), Some(15.0));
        assert_eq!(share_save_rate(200, 1, 1), Some(10.0));
    }

    #[test]
    fn insights_answer_is_read_by_metric_name() {
        let v: serde_json::Value = serde_json::from_str(r#"{"data":[{"name":"reach","values":[{"value":80}]},{"name":"views","values":[{"value":100}]},{"name":"saved","values":[{"value":4}]},{"name":"shares","total_value":{"value":2}}]}"#).unwrap();
        assert_eq!(parse_ig_insights(&v), (Some(100), Some(80), Some(4), Some(2)));
        let old: serde_json::Value = serde_json::from_str(r#"{"data":[{"name":"views","values":[{"value":"7"}]}]}"#).unwrap();
        assert_eq!(parse_ig_insights(&old), (Some(7), None, None, None));
    }

    #[test]
    fn ten_x_needs_five_posts_and_uses_the_median() {
        let mk = |d: u32, views: u64| ig(&format!("p{d}"), "texture", &format!("2026-12-{:02}T10:00:00+00:00", d), views, 0, 0);
        let few: Vec<PostPerf> = (1..=4).map(|d| mk(d, 100)).collect();
        assert!(ten_x_posts(&few).is_none());
        assert_eq!(median(vec![5, 1, 3]), Some(3));
        assert_eq!(median(vec![1, 3]), Some(2));
        let mut posts: Vec<PostPerf> = (1..=5).map(|d| mk(d, 100)).collect();
        posts.push(mk(6, 1000)); // exactly 10x the median (100)
        posts.push(mk(7, 999));
        let (med, hits) = ten_x_posts(&posts).unwrap();
        assert_eq!(med, 100);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "p6");
    }

    #[test]
    fn pins_top_three_by_rate_then_views_and_averages_formats() {
        let posts = vec![
            ig("a", "texture", "2026-12-01T10:00:00+00:00", 1000, 10, 10), // 20
            ig("b", "ranking", "2026-12-02T10:00:00+00:00", 500, 5, 5),    // 20, fewer views
            ig("c", "", "2026-12-03T10:00:00+00:00", 1000, 1, 0),          // 1
            ig("d", "texture", "2026-12-04T10:00:00+00:00", 1000, 20, 20), // 40
            PostPerf { platform: "instagram".into(), views: Some(50), ..Default::default() }, // not measured
        ];
        let top = top_reels(&posts, 3);
        let names: Vec<&str> = top.iter().map(|(p, _)| p.title.as_str()).collect();
        assert_eq!(names, vec!["d", "a", "b"]);
        let avg = format_averages(&posts);
        assert_eq!(avg[0], ("texture".to_string(), 30.0, 2));
        let r = instagram_report(&posts);
        assert!(r.contains("Instagram: shares + saves per 1,000 views") && r.contains("Pin these 3 Reels") && r.contains("shared video"), "{r}");
        assert_eq!(instagram_report(&[]), "");
    }

    #[test]
    fn tiktok_follow_up_at_one_percent_saves() {
        let row = |t: &str, views: u64, likes: u64, saves: u64| TikTokRow { title: t.into(), views, likes, saves, ..Default::default() };
        let rows = vec![row("Skin care 101 part 1", 1000, 60, 14), row("edge", 1000, 50, 10), row("low", 1000, 50, 9), row("none", 0, 0, 0)];
        let ups: Vec<&str> = tiktok_follow_ups(&rows).iter().map(|r| r.title.as_str()).collect();
        assert_eq!(ups, vec!["Skin care 101 part 1", "edge"]);
        let s = tiktok_report(&rows);
        assert!(s.contains("TikTok (hand-entered)") && s.contains("Make a follow-up") && s.contains("saves 1.4% (in range)"), "{s}");
        assert_eq!(next_part("Skin care 101 part 1"), Some(2));
        assert_eq!(next_part("Rice toner"), None);
    }

    #[test]
    fn shortform_lessons_empty_without_data_and_filled_with_it() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-18T00:00:00+00:00").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(shortform_lessons_from("beauty", &[], &[], now), "");
        assert_eq!(shortform_lessons("parent"), "");
        let posts = vec![
            ig("a", "texture", "2026-12-01T10:00:00+00:00", 1000, 10, 10),
            ig("b", "ranking", "2026-12-02T10:00:00+00:00", 1000, 1, 1),
            ig("c", "texture", "2026-12-03T10:00:00+00:00", 1000, 5, 5),
        ];
        let s = shortform_lessons_from("beauty", &posts, &[], now);
        assert!(s.contains("Instagram format 'texture' averages 15.0 shares+saves per 1,000 views (best)"), "{s}");
        assert!(s.contains("'ranking'") && s.contains("(weakest)"), "{s}");
        // Two measured Reels only, no TikTok: too little.
        assert_eq!(shortform_lessons_from("beauty", &posts[..2], &[], now), "");
        // Posts under 48 h old do not count.
        assert_eq!(shortform_lessons_from("beauty", &posts, &[], chrono::DateTime::parse_from_rfc3339("2026-12-03T11:00:00+00:00").unwrap().with_timezone(&chrono::Utc)), "");
        let tt = vec![TikTokRow { title: "Skin care 101 part 1".into(), views: 1000, saves: 14, ..Default::default() }];
        let s = shortform_lessons_from("beauty", &[], &tt, now);
        assert!(s.contains("'Skin care 101 part 1' saved by 1.4% -> make part 2"), "{s}");
    }
}

/// Short text for the Instagram/TikTok script prompt: which formats earned the most
/// shares + saves per 1,000 views, which to repeat. Empty when there is too little data.
/// Reads the saved Instagram results (data/performance/latest.json) and data/tiktok_stats.json;
/// no network. Only for the beauty shop.
#[allow(dead_code)]
pub fn shortform_lessons(shop: &str) -> String {
    if shop != "beauty" {
        return String::new();
    }
    let root = crate::models::project_root().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let saved = std::fs::read_to_string(root.join("data").join("performance").join("latest.json"))
        .or_else(|_| std::fs::read_to_string(std::path::Path::new("data").join("performance").join("latest.json")))
        .ok();
    let posts: Vec<PostPerf> = saved.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let rows = tiktok_load().ok().flatten().unwrap_or_default();
    shortform_lessons_from(shop, &posts, &rows, chrono::Utc::now())
}

/// "part 3" in a title -> Some(4).
fn next_part(title: &str) -> Option<u32> {
    let l = title.to_lowercase();
    let after = &l[l.rfind("part ")? + 5..];
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok().map(|n| n + 1)
}

/// Pure helper (tested): up to 6 short lines. Empty with fewer than 3 measured Instagram
/// Reels (older than 48 h) and no TikTok rows.
pub fn shortform_lessons_from(shop: &str, posts: &[PostPerf], rows: &[TikTokRow], now: chrono::DateTime<chrono::Utc>) -> String {
    if shop != "beauty" {
        return String::new();
    }
    let grown: Vec<PostPerf> = posts
        .iter()
        .filter(|p| p.shop == shop && p.platform == "instagram")
        .filter(|p| chrono::DateTime::parse_from_rfc3339(&p.posted_at).map(|t| now.signed_duration_since(t) >= chrono::Duration::hours(48)).unwrap_or(false))
        .cloned()
        .collect();
    let measured = measured_reels(&grown).len();
    let tt: Vec<&TikTokRow> = rows.iter().filter(|r| r.views > 0).collect();
    if measured < 3 && tt.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    if measured >= 3 {
        let named: Vec<(String, f32, usize)> = format_averages(&grown).into_iter().filter(|(f, _, _)| !f.trim().is_empty()).collect();
        if named.is_empty() {
            let all = measured_reels(&grown);
            let avg = all.iter().map(|(_, r)| *r).sum::<f32>() / all.len() as f32;
            lines.push(format!("Instagram Reels average {:.1} shares+saves per 1,000 views ({} measured)", avg, all.len()));
        } else {
            lines.push(format!("Instagram format '{}' averages {:.1} shares+saves per 1,000 views (best)", named[0].0, named[0].1));
            if named.len() >= 2 {
                let w = &named[named.len() - 1];
                lines.push(format!("Instagram format '{}' averages {:.1} shares+saves per 1,000 views (weakest)", w.0, w.1));
            }
        }
        if let Some((_, hits)) = ten_x_posts(&grown) {
            let mut seen: Vec<&str> = Vec::new();
            for p in hits.iter().filter(|p| !p.format.trim().is_empty()) {
                if !seen.contains(&p.format.as_str()) && seen.len() < 2 {
                    seen.push(p.format.as_str());
                    lines.push(format!("Repeat '{}' (one Reel beat usual views 10x)", p.format));
                }
            }
        }
    }
    let ups = tiktok_follow_ups(rows);
    for r in ups.iter().take(2) {
        let todo = match next_part(&r.title) {
            Some(n) => format!("make part {}", n),
            None => "make a follow-up".to_string(),
        };
        lines.push(format!("TikTok: '{}' saved by {:.1}% -> {}", r.title, pct(r.saves, r.views), todo));
    }
    if ups.is_empty() && !tt.is_empty() {
        let (saves, views) = tt.iter().fold((0u64, 0u64), |a, r| (a.0 + r.saves, a.1 + r.views));
        lines.push(format!("TikTok: saves average {:.1}% (goal 1-4%), add steps, a list or a warning worth saving", pct(saves, views)));
    }
    lines.truncate(6);
    lines.join("\n")
}
