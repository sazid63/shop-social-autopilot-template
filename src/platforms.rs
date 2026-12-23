// =============================================================================
// platforms.rs - posts straight to Facebook, Instagram, Pinterest and TikTok
// with the tokens from secrets.env, and uploads to YouTube (login: --cli login youtube <shop>).
//
//   Facebook   FB_PAGE_ID_<SHOP>, FB_PAGE_TOKEN_<SHOP>
//   Instagram  IG_USER_ID_<SHOP>, FB_PAGE_TOKEN_<SHOP> (or IG_TOKEN_<SHOP>) + R2 video link
//   Pinterest  PINTEREST_APP_ID/SECRET, PINTEREST_BOARD_ID_<SHOP>, login: --cli login pinterest <shop>
//   TikTok     TIKTOK_CLIENT_KEY/SECRET, login: --cli login tiktok <shop>  (video lands in your
//              TikTok inbox as a draft; TIKTOK_DIRECT=1 posts it directly once TikTok approved the app)
//
// <SHOP> is BEAUTY or PARENT. Nothing here has been run against the real
// platforms yet (it needs your tokens); request shapes are unit-tested.
// =============================================================================

use crate::models::PublishJob;
use crate::oauth::{env, upper};
use std::path::Path;

pub enum Outcome {
    Posted(String),
    CheckByHand(String),
    /// Not set up for this platform/shop (keys missing): skipped, or sent to Telegram.
    NotConfigured(String),
    /// Temporary problem (rate limit, server hiccup): try again later.
    Retry(String),
    /// The platform said no (bad token, rejected video...): send it to Telegram instead.
    Failed(String),
}

const GRAPH: &str = "https://graph.facebook.com/v21.0";

/// Pure helper (tested): what to do with a Facebook Graph API answer.
pub fn graph_result(status: u16, v: &serde_json::Value) -> Result<String, (bool, String)> {
    // Err((retry?, why))
    if status < 300 && v["error"].is_null() {
        return v["id"]
            .as_str()
            .map(|s| s.to_string())
            .or_else(|| v["post_id"].as_str().map(|s| s.to_string()))
            .ok_or((false, "Facebook answered without an id".to_string()));
    }
    let code = v["error"]["code"].as_i64().unwrap_or(0);
    let msg = v["error"]["message"].as_str().unwrap_or("unknown error");
    let retry = status >= 500 || [1, 2, 4, 17, 32, 341, 613].contains(&code);
    let hint = if code == 190 { " (the token is invalid or expired - make a new one)" } else { "" };
    Err((retry, format!("HTTP {} code {}: {}{}", status, code, msg, hint)))
}

/// Pure helper (tested): Instagram container status.
pub fn ig_status(v: &serde_json::Value) -> &'static str {
    match v["status_code"].as_str() {
        Some("FINISHED") => "done",
        Some("ERROR") | Some("EXPIRED") => "error",
        _ => "wait",
    }
}

pub fn instagram_media_form(video_url: &str, caption: &str, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("media_type", "REELS".into()),
        ("video_url", video_url.to_string()),
        ("caption", caption.chars().take(2200).collect()),
        ("share_to_feed", "true".into()),
        ("access_token", token.to_string()),
    ]
}

/// Tell Meta that a Reel is AI-made, using its own field (`is_ai_generated`, on both the
/// Facebook Page Reels and the Instagram media endpoints). A line in the caption is only
/// text to Meta. The flag follows the caption label, so real footage is never flagged.
pub fn with_ai_flag(mut form: Vec<(&'static str, String)>, caption: &str) -> Vec<(&'static str, String)> {
    if crate::publish::has_ai_label(caption) || caption.contains(crate::publish::ai_label().trim()) {
        form.push(("is_ai_generated", "true".into()));
    }
    form
}

/// Trial reels: Instagram shows the Reel to non-followers first and shares it with
/// followers only if it does well (SS_PERFORMANCE). Turned on per shop with
/// `IG_TRIAL_REELS=beauty` (comma list). Small accounts get almost no reach otherwise.
pub fn ig_trial_on(shop: &str) -> bool {
    std::env::var("IG_TRIAL_REELS")
        .map(|v| v.split(',').any(|s| s.trim().eq_ignore_ascii_case(shop)))
        .unwrap_or(false)
}

/// Turn a normal Reel form into a trial-reel form.
pub fn with_trial(mut form: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
    form.retain(|(k, _)| *k != "share_to_feed");
    form.push(("trial_params", r#"{"graduation_strategy":"SS_PERFORMANCE"}"#.to_string()));
    form
}

pub fn pinterest_pin_body(board: &str, title: &str, description: &str, link: &str, media_id: &str) -> serde_json::Value {
    serde_json::json!({
        "board_id": board,
        "title": title.chars().take(100).collect::<String>(),
        "description": description.chars().take(500).collect::<String>(),
        "link": link,
        "media_source": { "source_type": "video_id", "media_id": media_id, "cover_image_key_frame_time": 2000 }
    })
}

pub fn tiktok_init_body(size: u64, direct: bool, title: &str) -> serde_json::Value {
    let mut b = serde_json::json!({
        "source_info": { "source": "FILE_UPLOAD", "video_size": size, "chunk_size": size, "total_chunk_count": 1 }
    });
    if direct {
        let privacy = env("TIKTOK_PRIVACY").unwrap_or_else(|| "SELF_ONLY".to_string());
        b["post_info"] = serde_json::json!({ "title": title.chars().take(150).collect::<String>(), "privacy_level": privacy });
    }
    b
}

async fn get_json(client: &reqwest::Client, url: &str, bearer: Option<&str>) -> Result<(u16, serde_json::Value), String> {
    let mut r = client.get(url).timeout(std::time::Duration::from_secs(60));
    if let Some(b) = bearer {
        r = r.bearer_auth(b);
    }
    let resp = r.send().await.map_err(|e| e.without_url().to_string())?;
    let s = resp.status().as_u16();
    Ok((s, resp.json().await.unwrap_or(serde_json::Value::Null)))
}

fn to_outcome(r: Result<String, (bool, String)>) -> Outcome {
    match r {
        Ok(id) => Outcome::Posted(id),
        Err((true, why)) => Outcome::Retry(why),
        Err((false, why)) => Outcome::Failed(why),
    }
}

// ---------------------------------------------------------------- Facebook --

/// Pure helper (tested): the first comment under a Reel. Reel captions are rarely
/// tapped, a comment link is (10 Dec 2026: 1,370 FB views/week but ~15 site visits).
pub fn facebook_comment_text(job: &PublishJob, link: &str) -> String {
    let what = if job.title.trim().is_empty() { "this".to_string() } else { job.title.trim().to_string() };
    format!("\u{1F449} Full guide and where to buy for {}: {}\n(Affiliate link: we may earn a small commission.)", what, link)
}

/// Best effort: post the link as the first comment. Never fails the post (it is
/// already live, so a retry would post the video twice); problems are only logged.
async fn facebook_link_comment(client: &reqwest::Client, job: &PublishJob, video_id: &str, link: &str) {
    let s = upper(&job.shop);
    let Some(token) = env(&format!("FB_PAGE_TOKEN_{}", s)) else { return };
    if link.trim().is_empty() { return; }
    let message = facebook_comment_text(job, link);
    // A fresh Reel can refuse comments for a short while: try 3 times, 20 s apart.
    for attempt in 1..=3 {
        let r = client
            .post(format!("{}/{}/comments", GRAPH, video_id))
            .form(&[("message", message.as_str()), ("access_token", token.as_str())])
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                crate::logger::info(&format!("facebook: link comment added to {}", video_id));
                return;
            }
            Ok(resp) => {
                let st = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                crate::logger::warn(&format!("facebook: link comment try {attempt}/3 refused (HTTP {st}): {}", body.chars().take(200).collect::<String>()));
                // 403 = the page token lacks comment permission: retrying cannot help.
                if st == 403 { return; }
            }
            Err(e) => crate::logger::warn(&format!("facebook: link comment try {attempt}/3 failed: {}", e.without_url())),
        }
        if attempt < 3 { tokio::time::sleep(std::time::Duration::from_secs(20)).await; }
    }
}

async fn facebook(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str) -> Outcome {
    // Posted as a Facebook Reel (three steps: start, upload, finish). Plain page
    // use the Reels API for short-form videos.
    let s = upper(&job.shop);
    let (Some(page), Some(token)) = (env(&format!("FB_PAGE_ID_{}", s)), env(&format!("FB_PAGE_TOKEN_{}", s))) else {
        return Outcome::NotConfigured(format!("FB_PAGE_ID_{s} / FB_PAGE_TOKEN_{s} not set"));
    };
    let bytes = match std::fs::read(video) {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(format!("cannot read video: {}", e)),
    };
    let reels = format!("{}/{}/video_reels", GRAPH, page);
    // 1. start: Facebook gives a video id to upload into
    let resp = match client
        .post(&reels)
        .form(&[("upload_phase", "start"), ("access_token", token.as_str())])
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Facebook Reel start failed: {}", e.without_url())),
    };
    let st = resp.status().as_u16();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    let video_id = match v.get("video_id").and_then(|x| x.as_str().map(String::from).or_else(|| x.as_u64().map(|n| n.to_string()))) {
        Some(id) if st < 300 => id,
        _ => return to_outcome(graph_result(st, &v).and_then(|_| Err((false, "Facebook Reel start gave no video id".to_string())))),
    };
    // 2. upload the file itself
    let up = client
        .post(format!("https://rupload.facebook.com/video-upload/v21.0/{}", video_id))
        .header("Authorization", format!("OAuth {}", token))
        .header("offset", "0")
        .header("file_size", bytes.len().to_string())
        .body(bytes)
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await;
    match up {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            let st = r.status().as_u16();
            let body = r.text().await.unwrap_or_default();
            let msg = format!("Facebook Reel upload refused (HTTP {st}): {}", body.chars().take(200).collect::<String>());
            return if st >= 500 { Outcome::Retry(msg) } else { Outcome::Failed(msg) };
        }
        Err(e) => return Outcome::Retry(format!("Facebook Reel upload failed: {}", e.without_url())),
    }
    // 3. finish: publish it with the caption
    let finish = vec![
        ("upload_phase", "finish".to_string()),
        ("video_id", video_id.clone()),
        ("video_state", "PUBLISHED".to_string()),
        ("description", caption.to_string()),
        ("access_token", token.clone()),
    ];
    let finish = with_ai_flag(finish, caption);
    match client.post(&reels).form(&finish).timeout(std::time::Duration::from_secs(120)).send().await {
        Ok(resp) => {
            let st = resp.status().as_u16();
            let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
            if st < 300 && v.get("success").and_then(|b| b.as_bool()) == Some(true) {
                Outcome::Posted(video_id)
            } else {
                to_outcome(graph_result(st, &v).map(|_| video_id))
            }
        }
        Err(e) => Outcome::Retry(format!("Facebook Reel publish failed: {}", e.without_url())),
    }
}

// --------------------------------------------------------------- Instagram --

/// Form for Instagram's resumable (direct file) upload: no public link needed.
pub fn instagram_resumable_form(caption: &str, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("media_type", "REELS".into()),
        ("upload_type", "resumable".into()),
        ("share_to_feed", "true".into()),
        ("caption", caption.chars().take(2200).collect()),
        ("access_token", token.to_string()),
    ]
}

/// True for an Instagram failure that happens before anything is published
/// (the container never finished), so trying another way cannot post twice.
pub fn ig_failed_before_publish(msg: &str) -> bool {
    msg.starts_with("Instagram could not process the video") || msg.starts_with("Instagram direct upload refused")
}

/// Instagram: send the file straight to Meta first (resumable upload, no hosting). From 12 to
/// 15 Dec 2026 every Reel made from a storage link (B2) ended "could not process the video",
/// while the same file sent directly was accepted. The link is only a backup.
async fn instagram(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str, video_url: Option<&str>) -> Outcome {
    let first = instagram_via(client, job, video, caption, None).await;
    match (&first, video_url) {
        (Outcome::Failed(m), Some(url)) if ig_failed_before_publish(m) => {
            eprintln!("[instagram] direct upload did not work ({m}); trying the storage link");
            instagram_via(client, job, video, caption, Some(url)).await
        }
        _ => first,
    }
}

async fn instagram_via(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str, video_url: Option<&str>) -> Outcome {
    if ig_trial_on(&job.shop) {
        match instagram_once(client, job, video, caption, video_url, true).await {
            Outcome::Posted(id) => return Outcome::Posted(id),
            Outcome::NotConfigured(m) => return Outcome::NotConfigured(m),
            Outcome::CheckByHand(m) => return Outcome::CheckByHand(m),
            Outcome::Retry(m) | Outcome::Failed(m) => {
                // Meta's trial-reel publish is known to fail at times (HTTP 500, code 2).
                // Nothing was published, so post it as a normal Reel instead.
                eprintln!("[instagram] trial reel failed ({m}); posting as a normal Reel");
            }
        }
    }
    instagram_once(client, job, video, caption, video_url, false).await
}

async fn instagram_once(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str, video_url: Option<&str>, trial: bool) -> Outcome {
    let s = upper(&job.shop);
    let Some(ig) = env(&format!("IG_USER_ID_{}", s)) else {
        return Outcome::NotConfigured(format!("IG_USER_ID_{s} not set"));
    };
    let Some(token) = env(&format!("IG_TOKEN_{}", s)).or_else(|| env(&format!("FB_PAGE_TOKEN_{}", s))) else {
        return Outcome::NotConfigured(format!("FB_PAGE_TOKEN_{s} not set"));
    };
    // 1. create the container. With a public link Instagram fetches the video;
    // without one we send the file straight to Meta (resumable upload, no hosting).
    let form = match video_url {
        Some(u) => instagram_media_form(u, caption, &token),
        None => instagram_resumable_form(caption, &token),
    };
    let form = if trial { with_trial(form) } else { form };
    let form = with_ai_flag(form, caption);
    let resp = match client
        .post(format!("{}/{}/media", GRAPH, ig))
        .form(&form)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Instagram request failed: {}", e.without_url())),
    };
    let st = resp.status().as_u16();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    let container = match graph_result(st, &v) {
        Ok(id) => id,
        Err(e) => return to_outcome(Err(e)),
    };
    if video_url.is_none() {
        let bytes = match std::fs::read(video) {
            Ok(b) => b,
            Err(e) => return Outcome::Failed(format!("could not read the video file: {e}")),
        };
        let up = client
            .post(format!("https://rupload.facebook.com/ig-api-upload/v21.0/{}", container))
            .header("Authorization", format!("OAuth {}", token))
            .header("offset", "0")
            .header("file_size", bytes.len().to_string())
            .body(bytes)
            .timeout(std::time::Duration::from_secs(300))
            .send()
            .await;
        match up {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => {
                let st = r.status().as_u16();
                let body = r.text().await.unwrap_or_default();
                let msg = format!("Instagram direct upload refused (HTTP {st}): {}", body.chars().take(200).collect::<String>());
                return if st >= 500 { Outcome::Retry(msg) } else { Outcome::Failed(msg) };
            }
            Err(e) => return Outcome::Retry(format!("Instagram upload failed: {}", e.without_url())),
        }
    }
    // 2. wait until Instagram has processed the video (up to 5 minutes)
    let mut finished = false;
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let url = format!("{}/{}?fields=status_code,status&access_token={}", GRAPH, container, token);
        match get_json(client, &url, None).await {
            Ok((_, v)) => match ig_status(&v) {
                "done" => {
                    finished = true;
                    break;
                }
                "error" => {
                    // Instagram's own reason, e.g. "Error: ... video format" (kept short).
                    let why: String = v["status"].as_str().unwrap_or("").chars().take(160).collect();
                    let sep = if why.is_empty() { "" } else { ": " };
                    return Outcome::Failed(format!("Instagram could not process the video{sep}{why}"));
                }
                _ => {}
            },
            Err(_) => {}
        }
    }
    if !finished {
        return Outcome::Retry("Instagram is still processing the video".to_string());
    }
    // 3. publish
    match client
        .post(format!("{}/{}/media_publish", GRAPH, ig))
        .form(&[("creation_id", container.as_str()), ("access_token", token.as_str())])
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
    {
        Ok(resp) => {
            let st = resp.status().as_u16();
            let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
            to_outcome(graph_result(st, &v))
        }
        Err(e) => Outcome::Retry(format!("Instagram publish failed: {}", e.without_url())),
    }
}

// --------------------------------------------------------------- Pinterest --

async fn pinterest(client: &reqwest::Client, job: &PublishJob, video: &Path, description: &str, link: &str) -> Outcome {
    let s = upper(&job.shop);
    let Some(board) = env(&format!("PINTEREST_BOARD_ID_{}", s)) else {
        return Outcome::NotConfigured(format!("PINTEREST_BOARD_ID_{s} not set"));
    };
    let token = match crate::oauth::access_token(client, "pinterest", &job.shop).await {
        Ok(t) => t,
        Err(e) => return Outcome::NotConfigured(e),
    };
    let api = "https://api.pinterest.com/v5";
    // 1. register the video
    let reg = match client.post(format!("{}/media", api)).bearer_auth(&token).json(&serde_json::json!({"media_type":"video"})).send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Pinterest request failed: {}", e.without_url())),
    };
    let st = reg.status().as_u16();
    let v: serde_json::Value = reg.json().await.unwrap_or(serde_json::Value::Null);
    if st >= 300 {
        return pin_fail(st, &v);
    }
    let (Some(media_id), Some(upload_url)) = (v["media_id"].as_str().map(String::from), v["upload_url"].as_str().map(String::from)) else {
        return Outcome::Failed("Pinterest did not give an upload address".to_string());
    };
    // 2. upload the file to the address Pinterest gave us
    let bytes = match std::fs::read(video) {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(format!("cannot read video: {}", e)),
    };
    let mut form = reqwest::multipart::Form::new();
    if let Some(params) = v["upload_parameters"].as_object() {
        for (k, val) in params {
            form = form.text(k.clone(), val.as_str().unwrap_or("").to_string());
        }
    }
    let part = match reqwest::multipart::Part::bytes(bytes).file_name("video.mp4").mime_str("video/mp4") {
        Ok(p) => p,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    form = form.part("file", part);
    match client.post(&upload_url).multipart(form).timeout(std::time::Duration::from_secs(300)).send().await {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => return Outcome::Retry(format!("Pinterest upload answered {}", r.status().as_u16())),
        Err(e) => return Outcome::Retry(format!("Pinterest upload failed: {}", e.without_url())),
    }
    // 3. wait until Pinterest has processed it (up to 5 minutes)
    let mut ready = false;
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        if let Ok((_, m)) = get_json(client, &format!("{}/media/{}", api, media_id), Some(&token)).await {
            match m["status"].as_str() {
                Some("succeeded") => {
                    ready = true;
                    break;
                }
                Some("failed") => return Outcome::Failed("Pinterest could not process the video".to_string()),
                _ => {}
            }
        }
    }
    if !ready {
        return Outcome::Retry("Pinterest is still processing the video".to_string());
    }
    // 4. create the pin
    let body = pinterest_pin_body(&board, &job.title, description, link, &media_id);
    match client.post(format!("{}/pins", api)).bearer_auth(&token).json(&body).send().await {
        Ok(r) => {
            let st = r.status().as_u16();
            let v: serde_json::Value = r.json().await.unwrap_or(serde_json::Value::Null);
            if st < 300 {
                Outcome::Posted(v["id"].as_str().unwrap_or("pinned").to_string())
            } else {
                pin_fail(st, &v)
            }
        }
        Err(e) => Outcome::Retry(format!("Pinterest pin failed: {}", e.without_url())),
    }
}

fn pin_fail(status: u16, v: &serde_json::Value) -> Outcome {
    let why = format!("Pinterest HTTP {}: {}", status, v["message"].as_str().unwrap_or("rejected"));
    if status >= 500 || status == 429 { Outcome::Retry(why) } else { Outcome::Failed(why) }
}

// ----------------------------------------------------------------- YouTube --

/// Pure helper (tested): YouTube title (max 100 characters, ends with #Shorts).
pub fn youtube_title(title: &str) -> String {
    let tag = " #Shorts";
    let room = 100 - tag.len();
    let t: String = title.trim().chars().take(room).collect();
    format!("{}{}", t.trim_end(), tag)
}

/// Pure helper (tested): the metadata sent with the upload.
pub fn youtube_meta(title: &str, description: &str, tags: &[String]) -> serde_json::Value {
    let tags: Vec<String> = tags.iter().map(|t| t.trim().trim_start_matches('#').to_string()).filter(|t| !t.is_empty()).take(15).collect();
    // YouTube rejects < and > in titles and descriptions.
    let clean = |s: &str| s.replace(['<', '>'], "");
    serde_json::json!({
        "snippet": {
            "title": clean(&youtube_title(title)),
            "description": clean(&description.chars().take(4900).collect::<String>()),
            "tags": tags,
            "categoryId": "26"
        },
        "status": { "privacyStatus": "public", "selfDeclaredMadeForKids": false, "containsSyntheticMedia": true }
    })
}

fn yt_fail(status: u16, v: &serde_json::Value) -> Outcome {
    let why = format!("YouTube HTTP {}: {}", status, v["error"]["message"].as_str().unwrap_or("rejected"));
    let reason = v["error"]["errors"][0]["reason"].as_str().unwrap_or("");
    if status >= 500 || status == 429 || reason.contains("rateLimit") {
        Outcome::Retry(why)
    } else if reason == "quotaExceeded" || reason == "uploadLimitExceeded" {
        Outcome::Retry(format!("{} (daily quota; tries again later)", why))
    } else {
        Outcome::Failed(why)
    }
}

/// Resumable upload: 1. send the metadata, get an upload address; 2. send the file.
async fn youtube(client: &reqwest::Client, job: &PublishJob, video: &Path, description: &str) -> Outcome {
    let token = match crate::oauth::access_token(client, "youtube", &job.shop).await {
        Ok(t) => t,
        Err(e) => return Outcome::NotConfigured(e),
    };
    let bytes = match std::fs::read(video) {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(format!("cannot read video: {}", e)),
    };
    let mut meta = youtube_meta(&job.title, description, &crate::publish::search_tags(job, 15, 450));
    if job.shop == "beauty" { meta["status"]["containsSyntheticMedia"] = false.into(); }
    let start = client
        .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
        .bearer_auth(&token)
        .header("X-Upload-Content-Type", "video/mp4")
        .header("X-Upload-Content-Length", bytes.len().to_string())
        .json(&meta)
        .send()
        .await;
    let r = match start {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("YouTube request failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let Some(upload_url) = r.headers().get("location").and_then(|h| h.to_str().ok()).map(String::from) else {
        let v: serde_json::Value = r.json().await.unwrap_or(serde_json::Value::Null);
        return yt_fail(st, &v);
    };
    let r = match client
        .put(&upload_url)
        .bearer_auth(&token)
        .header("Content-Type", "video/mp4")
        .timeout(std::time::Duration::from_secs(600))
        .body(bytes)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) if job.shop == "beauty" => return Outcome::CheckByHand(format!("Check YouTube Studio before retrying after upload transport failure: {}",e.without_url())),
        Err(e) => return Outcome::Retry(format!("YouTube upload failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let v: serde_json::Value = r.json().await.unwrap_or(serde_json::Value::Null);
    if job.shop == "beauty" && (st >= 500 || st == 408 || (st < 300 && !v["id"].is_string())) { return Outcome::CheckByHand(format!("Check YouTube Studio: upload result uncertain (HTTP {st})")); }
    if st >= 300 {
        return yt_fail(st, &v);
    }
    let Some(id) = v["id"].as_str() else {
        return Outcome::Failed("YouTube answered without a video id".to_string());
    };
    if v["status"]["privacyStatus"].as_str() == Some("private") {
        // Google keeps uploads from un-audited API projects private.
        crate::logger::warn(&format!("youtube: {} uploaded as PRIVATE (API project not audited yet) - set it to Public in YouTube Studio", id));
        return Outcome::Posted(format!("{} (private until audit)", id));
    }
    Outcome::Posted(id.to_string())
}

// ------------------------------------------------------------------ TikTok --

async fn tiktok(client: &reqwest::Client, job: &PublishJob, video: &Path) -> Outcome {
    let token = match crate::oauth::access_token(client, "tiktok", &job.shop).await {
        Ok(t) => t,
        Err(e) => return Outcome::NotConfigured(e),
    };
    let bytes = match std::fs::read(video) {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(format!("cannot read video: {}", e)),
    };
    let size = bytes.len() as u64;
    let direct = env("TIKTOK_DIRECT").map(|v| v == "1").unwrap_or(false);
    let init_url = if direct {
        "https://open.tiktokapis.com/v2/post/publish/video/init/"
    } else {
        "https://open.tiktokapis.com/v2/post/publish/inbox/video/init/"
    };
    let resp = match client
        .post(init_url)
        .bearer_auth(&token)
        .json(&tiktok_init_body(size, direct, &job.title))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("TikTok request failed: {}", e.without_url())),
    };
    let st = resp.status().as_u16();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    let code = v["error"]["code"].as_str().unwrap_or("ok");
    if st >= 300 || code != "ok" {
        let why = format!("TikTok {} {}", code, v["error"]["message"].as_str().unwrap_or(""));
        return if st >= 500 || code == "rate_limit_exceeded" { Outcome::Retry(why) } else { Outcome::Failed(why) };
    }
    let (Some(upload_url), publish_id) = (v["data"]["upload_url"].as_str(), v["data"]["publish_id"].as_str().unwrap_or("tiktok")) else {
        return Outcome::Failed("TikTok did not give an upload address".to_string());
    };
    match client
        .put(upload_url)
        .header("Content-Type", "video/mp4")
        .header("Content-Range", format!("bytes 0-{}/{}", size.saturating_sub(1), size))
        .body(bytes)
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => Outcome::Posted(format!("{}{}", publish_id, if direct { "" } else { " (in your TikTok inbox: open TikTok and tap Post)" })),
        Ok(r) => Outcome::Retry(format!("TikTok upload answered {}", r.status().as_u16())),
        Err(e) => Outcome::Retry(format!("TikTok upload failed: {}", e.without_url())),
    }
}

/// List the boards (id + name) so you can copy the id into PINTEREST_BOARD_ID_<SHOP>.
pub async fn pinterest_boards(client: &reqwest::Client, shop: &str) -> Result<Vec<(String, String)>, String> {
    let token = crate::oauth::access_token(client, "pinterest", shop).await?;
    let (st, v) = get_json(client, "https://api.pinterest.com/v5/boards?page_size=50", Some(&token)).await?;
    if st >= 300 {
        return Err(format!("Pinterest HTTP {}: {}", st, v["message"].as_str().unwrap_or("refused")));
    }
    Ok(v["items"]
        .as_array()
        .map(|a| a.iter().map(|b| (b["id"].as_str().unwrap_or("").to_string(), b["name"].as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default())
}

// ----------------------------------------------------------------- Bluesky --
//   BLUESKY_HANDLE_<SHOP>, BLUESKY_APP_PASSWORD_<SHOP> (Settings > Privacy and security > App passwords)

/// Pure helper (tested): post text (max 300 characters) with the link made clickable.
pub fn bluesky_record(text: &str, link: &str, blob: &serde_json::Value, alt: &str, now: &str) -> serde_json::Value {
    let mut text: String = text.chars().take(300).collect();
    if !link.is_empty() && !text.contains(link) {
        // keep the link whole: shorten the words, never the link
        let room = 300usize.saturating_sub(link.chars().count() + 2);
        text = format!("{}\n\n{}", text.chars().take(room).collect::<String>().trim_end(), link);
    }
    let mut rec = serde_json::json!({
        "$type": "app.bsky.feed.post",
        "text": text,
        "createdAt": now,
        "langs": ["en"],
        "embed": {
            "$type": "app.bsky.embed.video",
            "video": blob,
            "alt": alt.chars().take(1000).collect::<String>(),
            "aspectRatio": { "width": 1080, "height": 1920 }
        }
    });
    if let Some(start) = (!link.is_empty()).then(|| text.find(link)).flatten() {
        rec["facets"] = serde_json::json!([{
            "index": { "byteStart": start, "byteEnd": start + link.len() },
            "features": [{ "$type": "app.bsky.richtext.facet#link", "uri": link }]
        }]);
    }
    rec
}

fn bsky_fail(what: &str, status: u16, v: &serde_json::Value) -> Outcome {
    let why = format!("Bluesky {} HTTP {}: {} {}", what, status, v["error"].as_str().unwrap_or(""), v["message"].as_str().unwrap_or(""));
    if status >= 500 || status == 429 { Outcome::Retry(why) } else { Outcome::Failed(why) }
}

// ----------------------------------------------------------------- Threads --

/// Threads video post: create a container from a public video link, wait until
/// Threads has processed it, then publish. Needs THREADS_USER_ID_<SHOP> + THREADS_TOKEN_<SHOP>
/// (long-lived, 60 days).
async fn threads(client: &reqwest::Client, job: &PublishJob, caption: &str, video_url: Option<&str>) -> Outcome {
    let s = upper(&job.shop);
    let (Some(uid), Some(token)) = (env(&format!("THREADS_USER_ID_{s}")), env(&format!("THREADS_TOKEN_{s}"))) else {
        return Outcome::NotConfigured(format!("THREADS_USER_ID_{s} / THREADS_TOKEN_{s} not set"));
    };
    let Some(url) = video_url else {
        return Outcome::Failed("Threads needs a public video link".to_string());
    };
    let base = "https://graph.threads.net/v1.0";
    let text: String = caption.chars().take(500).collect();
    let form = [("media_type", "VIDEO"), ("video_url", url), ("text", text.as_str()), ("access_token", token.as_str())];
    let created = match client.post(format!("{base}/{uid}/threads")).form(&form).send().await {
        Ok(r) => { let st = r.status().as_u16(); (st, r.json::<serde_json::Value>().await.unwrap_or_default()) }
        Err(e) => return Outcome::Retry(format!("Threads create failed: {}", e.without_url())),
    };
    let cid = match graph_result(created.0, &created.1) {
        Ok(id) => id,
        Err((true, why)) => return Outcome::Retry(format!("Threads create: {why}")),
        Err((false, why)) => return Outcome::Failed(format!("Threads create: {why}")),
    };
    // Video processing usually takes under a minute; wait up to 5.
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let v: serde_json::Value = match client.get(format!("{base}/{cid}")).query(&[("fields", "status,error_message"), ("access_token", token.as_str())]).send().await {
            Ok(r) => r.json().await.unwrap_or_default(),
            Err(_) => continue,
        };
        match v["status"].as_str().unwrap_or("") {
            "FINISHED" => break,
            "ERROR" | "EXPIRED" => return Outcome::Failed(format!("Threads processing: {}", v["error_message"].as_str().unwrap_or("error"))),
            _ => {}
        }
    }
    let published = match client.post(format!("{base}/{uid}/threads_publish")).form(&[("creation_id", cid.as_str()), ("access_token", token.as_str())]).send().await {
        Ok(r) => { let st = r.status().as_u16(); (st, r.json::<serde_json::Value>().await.unwrap_or_default()) }
        Err(e) => return Outcome::Retry(format!("Threads publish failed: {}", e.without_url())),
    };
    match graph_result(published.0, &published.1) {
        Ok(id) => Outcome::Posted(format!("threads:{id}")),
        Err((true, why)) => Outcome::Retry(format!("Threads publish: {why}")),
        Err((false, why)) => Outcome::Failed(format!("Threads publish: {why}")),
    }
}

async fn bluesky(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str, link: &str) -> Outcome {
    let s = upper(&job.shop);
    let (Some(handle), Some(pass)) = (env(&format!("BLUESKY_HANDLE_{}", s)), env(&format!("BLUESKY_APP_PASSWORD_{}", s))) else {
        return Outcome::NotConfigured(format!("BLUESKY_HANDLE_{s} / BLUESKY_APP_PASSWORD_{s} not set"));
    };
    let pds = env("BLUESKY_PDS").unwrap_or_else(|| "https://bsky.social".to_string());
    // 1. log in
    let resp = match client
        .post(format!("{}/xrpc/com.atproto.server.createSession", pds))
        .json(&serde_json::json!({ "identifier": handle.trim_start_matches('@'), "password": pass }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Bluesky login failed: {}", e.without_url())),
    };
    let st = resp.status().as_u16();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if st >= 300 {
        return bsky_fail("login", st, &v);
    }
    let (Some(jwt), Some(did)) = (v["accessJwt"].as_str(), v["did"].as_str()) else {
        return Outcome::Failed("Bluesky login gave no token".to_string());
    };
    // 2. upload the video (max 100 MB, 3 min)
    let bytes = match std::fs::read(video) {
        Ok(b) => b,
        Err(e) => return Outcome::Failed(format!("cannot read video: {}", e)),
    };
    let resp = match client
        .post(format!("{}/xrpc/com.atproto.repo.uploadBlob", pds))
        .bearer_auth(jwt)
        .header("Content-Type", "video/mp4")
        .body(bytes)
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Bluesky upload failed: {}", e.without_url())),
    };
    let st = resp.status().as_u16();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if st >= 300 || v["blob"].is_null() {
        return bsky_fail("upload", st, &v);
    }
    // 3. make the post
    let rec = bluesky_record(caption, link, &v["blob"], &job.title, &chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    let resp = match client
        .post(format!("{}/xrpc/com.atproto.repo.createRecord", pds))
        .bearer_auth(jwt)
        .json(&serde_json::json!({ "repo": did, "collection": "app.bsky.feed.post", "record": rec }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Bluesky post failed: {}", e.without_url())),
    };
    let st = resp.status().as_u16();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if st >= 300 {
        return bsky_fail("post", st, &v);
    }
    let rkey = v["uri"].as_str().and_then(|u| u.rsplit('/').next()).unwrap_or("");
    Outcome::Posted(format!("https://bsky.app/profile/{}/post/{}", handle.trim_start_matches('@'), rkey))
}

// ---------------------------------------------------------------- dispatch --

pub async fn post(
    client: &reqwest::Client,
    platform_key: &str,
    job: &PublishJob,
    video: &Path,
    caption: &str,
    link: &str,
    video_url: Option<&str>,
) -> Outcome {
    if !std::env::var("PUBLISH_MODE").map(|v| v.eq_ignore_ascii_case("live")).unwrap_or(false) {
        return Outcome::NotConfigured("Live publishing is disabled; explicitly set PUBLISH_MODE=live".into());
    }
    if platform_key == "youtube" && !crate::beauty_yt::permitted(job) { return Outcome::NotConfigured("Beauty YouTube requires the reviewed queue and selected uploader".into()); }
    // Safety net for every platform: a caption without the AI label is never sent.
    let labeled;
    let caption = if (platform_key == "youtube" && job.shop == "beauty") || crate::publish::has_ai_label(caption) { caption } else { labeled = crate::publish::with_ai_label(caption, 2200); &labeled };
    match platform_key {
        "facebook" => {
            let out = facebook(client, job, video, caption).await;
            if let Outcome::Posted(id) = &out { facebook_link_comment(client, job, id, link).await; }
            out
        }
        "instagram" => instagram(client, job, video, caption, video_url).await,
        "pinterest" => pinterest(client, job, video, caption, link).await,
        "tiktok" => tiktok(client, job, video).await,
        "youtube" => youtube(client, job, video, caption).await,
        "bluesky" => bluesky(client, job, video, caption, link).await,
        "threads" => threads(client, job, caption, video_url).await,
        "telegram" => crate::more_platforms::telegram(client, job, video, caption).await,
        "mastodon" => crate::more_platforms::mastodon(client, "MASTODON", job, video, caption).await,
        "pixelfed" => crate::more_platforms::mastodon(client, "PIXELFED", job, video, caption).await,
        "tumblr" => crate::more_platforms::tumblr(client, job, video, caption, link).await,
        "dailymotion" => crate::more_platforms::dailymotion(client, job, video, caption).await,
        _ => Outcome::NotConfigured("no poster for this platform (TikTok/Pinterest go through Metricool)".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facebook_comment_has_link_and_disclosure() {
        let job = PublishJob::new("v1", "beauty", crate::models::Platform::Facebook, "SampleBrand Hydrating Serum", "d", vec![], "2026-01-01T00:00:00Z");
        let c = facebook_comment_text(&job, "https://beauty.example.invalid/products/x?utm_source=facebook");
        assert!(c.contains("SampleBrand Hydrating Serum"));
        assert!(c.contains("https://beauty.example.invalid/products/x?utm_source=facebook"));
        assert!(c.to_lowercase().contains("affiliate"));
    }

    #[test]
    fn youtube_title_and_meta() {
        let long = "x".repeat(150);
        let t = youtube_title(&long);
        assert!(t.chars().count() <= 100 && t.ends_with(" #Shorts"));
        let m = youtube_meta("A <b> title", "desc", &["#kbeauty".to_string(), " ".to_string()]);
        assert_eq!(m["snippet"]["title"], "A b title #Shorts");
        assert_eq!(m["snippet"]["tags"], serde_json::json!(["kbeauty"]));
        assert_eq!(m["status"]["privacyStatus"], "public");
        assert_eq!(m["status"]["selfDeclaredMadeForKids"], false);
    }

    #[test]
    fn ai_made_reels_carry_metas_ai_flag() {
        let form = |caption: &str| with_ai_flag(instagram_resumable_form(caption, "t"), caption);
        let flagged = |f: &[(&'static str, String)]| f.iter().any(|(k, v)| *k == "is_ai_generated" && v == "true");
        assert!(flagged(&form("Hook\n\nMade with AI: AI-generated visuals and voice.")));
        assert!(!flagged(&form("Real footage of the product")));
    }

    #[test]
    fn instagram_trial_form() {
        let f = with_trial(instagram_media_form("https://x/v.mp4", "cap", "t"));
        assert!(f.iter().any(|(k, v)| *k == "trial_params" && v.contains("SS_PERFORMANCE")));
        assert!(!f.iter().any(|(k, _)| *k == "share_to_feed"));
    }

    #[test]
    fn instagram_direct_upload_form() {
        let f = instagram_resumable_form("hi", "tok");
        assert!(f.iter().any(|(k, v)| *k == "upload_type" && v == "resumable"));
        assert!(f.iter().any(|(k, v)| *k == "media_type" && v == "REELS"));
        assert!(!f.iter().any(|(k, _)| *k == "video_url"));
    }

    #[test]
    fn graph_answers_are_classified() {
        assert_eq!(graph_result(200, &serde_json::json!({"id":"123"})).unwrap(), "123");
        let expired = graph_result(400, &serde_json::json!({"error":{"code":190,"message":"Error validating access token"}})).unwrap_err();
        assert!(!expired.0 && expired.1.contains("expired"));
        let limited = graph_result(400, &serde_json::json!({"error":{"code":4,"message":"too many calls"}})).unwrap_err();
        assert!(limited.0);
        assert!(graph_result(503, &serde_json::json!({})).unwrap_err().0);
        assert!(graph_result(200, &serde_json::json!({})).is_err());
    }

    #[test]
    fn bluesky_post_keeps_link_clickable_and_short() {
        let blob = serde_json::json!({"$type":"blob","ref":{"$link":"x"},"mimeType":"video/mp4","size":1});
        let link = "https://beauty.example.invalid/a?utm_source=bluesky";
        let r = bluesky_record(&"é".repeat(400), link, &blob, "alt", "2026-11-26T00:00:00.000Z");
        let text = r["text"].as_str().unwrap();
        assert!(text.chars().count() <= 300 && text.ends_with(link));
        let start = r["facets"][0]["index"]["byteStart"].as_u64().unwrap() as usize;
        let end = r["facets"][0]["index"]["byteEnd"].as_u64().unwrap() as usize;
        assert_eq!(&text.as_bytes()[start..end], link.as_bytes());
        assert_eq!(r["embed"]["$type"], "app.bsky.embed.video");
        assert!(bluesky_record("hi", "", &blob, "a", "t").get("facets").is_none());
    }

    #[test]
    fn instagram_status_words() {
        assert_eq!(ig_status(&serde_json::json!({"status_code":"FINISHED"})), "done");
        assert_eq!(ig_status(&serde_json::json!({"status_code":"IN_PROGRESS"})), "wait");
        assert_eq!(ig_status(&serde_json::json!({"status_code":"ERROR"})), "error");
    }

    #[test]
    fn request_bodies_have_the_right_fields() {
        let f = instagram_media_form("https://v/x.mp4", "hi", "tok");
        assert!(f.iter().any(|(k, v)| *k == "media_type" && v == "REELS"));
        assert!(f.iter().any(|(k, v)| *k == "video_url" && v == "https://v/x.mp4"));
        let p = pinterest_pin_body("b1", &"t".repeat(300), &"d".repeat(900), "https://l", "m1");
        assert_eq!(p["title"].as_str().unwrap().len(), 100);
        assert_eq!(p["description"].as_str().unwrap().len(), 500);
        assert_eq!(p["media_source"]["source_type"], "video_id");
        let t = tiktok_init_body(1234, false, "x");
        assert_eq!(t["source_info"]["chunk_size"], 1234);
        assert!(t.get("post_info").is_none());
        assert!(tiktok_init_body(1, true, "x").get("post_info").is_some());
    }

    #[test]
    fn instagram_fallback_only_before_publish() {
        assert!(ig_failed_before_publish("Instagram could not process the video"));
        assert!(ig_failed_before_publish("Instagram could not process the video: Error: bad format"));
        assert!(ig_failed_before_publish("Instagram direct upload refused (HTTP 400): x"));
        assert!(!ig_failed_before_publish("HTTP 400 code 10: Application does not have permission"));
        assert!(!ig_failed_before_publish("Instagram publish failed: timeout"));
    }
}
