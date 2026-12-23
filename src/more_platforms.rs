//! Extra free networks (Dec 2026): Telegram channel, Mastodon (and Pixelfed, same API),
//! Tumblr (OAuth 1.0a) and Dailymotion. Each needs its own keys per shop in secrets.env;
//! without them the post is NotConfigured and simply skipped.
use crate::models::PublishJob;
use crate::oauth::{env, upper};
use crate::platforms::Outcome;
use std::path::Path;

fn read(video: &Path) -> Result<Vec<u8>, Outcome> {
    std::fs::read(video).map_err(|e| Outcome::Failed(format!("cannot read video: {e}")))
}

fn http_outcome(what: &str, status: u16, body: &str) -> Outcome {
    let short: String = body.chars().take(300).collect();
    if status == 429 || status >= 500 {
        Outcome::Retry(format!("{what} HTTP {status}: {short}"))
    } else {
        Outcome::Failed(format!("{what} HTTP {status}: {short}"))
    }
}

fn video_part(bytes: Vec<u8>) -> reqwest::multipart::Part {
    reqwest::multipart::Part::bytes(bytes).file_name("video.mp4").mime_str("video/mp4").expect("mime")
}

// ---------------------------------------------------------------- Telegram --

/// Posts the video to the shop's public channel through the poster bot (bot must be channel admin).
pub async fn telegram(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str) -> Outcome {
    let s = upper(&job.shop);
    let (Some(token), Some(chat)) = (env("TELEGRAM_POSTER_BOT_TOKEN"), env(&format!("TELEGRAM_CHANNEL_{s}"))) else {
        return Outcome::NotConfigured(format!("TELEGRAM_POSTER_BOT_TOKEN / TELEGRAM_CHANNEL_{s} not set"));
    };
    let bytes = match read(video) { Ok(b) => b, Err(o) => return o };
    let form = reqwest::multipart::Form::new()
        .text("chat_id", chat)
        .text("caption", caption.chars().take(1024).collect::<String>())
        .text("supports_streaming", "true")
        .part("video", video_part(bytes));
    let r = match client.post(format!("https://api.telegram.org/bot{token}/sendVideo")).multipart(form)
        .timeout(std::time::Duration::from_secs(300)).send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Telegram upload failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let v: serde_json::Value = r.json().await.unwrap_or_default();
    if v["ok"].as_bool() == Some(true) {
        Outcome::Posted(format!("telegram:{}", v["result"]["message_id"]))
    } else {
        http_outcome("Telegram", st, &v["description"].to_string())
    }
}

// ------------------------------------------------------- Mastodon / Pixelfed --

/// `prefix` is "MASTODON" or "PIXELFED": needs <PREFIX>_INSTANCE_<SHOP> (https://host) and <PREFIX>_TOKEN_<SHOP>.
pub async fn mastodon(client: &reqwest::Client, prefix: &str, job: &PublishJob, video: &Path, caption: &str) -> Outcome {
    let s = upper(&job.shop);
    let (Some(inst), Some(token)) = (env(&format!("{prefix}_INSTANCE_{s}")), env(&format!("{prefix}_TOKEN_{s}"))) else {
        return Outcome::NotConfigured(format!("{prefix}_INSTANCE_{s} / {prefix}_TOKEN_{s} not set"));
    };
    let inst = inst.trim_end_matches('/').to_string();
    let bytes = match read(video) { Ok(b) => b, Err(o) => return o };
    let form = reqwest::multipart::Form::new()
        .text("description", job.title.clone())
        .part("file", video_part(bytes));
    let r = match client.post(format!("{inst}/api/v2/media")).bearer_auth(&token).multipart(form)
        .timeout(std::time::Duration::from_secs(300)).send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("{prefix} upload failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    if st >= 300 { return http_outcome(&format!("{prefix} upload"), st, &text); }
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let Some(mid) = v["id"].as_str().map(|x| x.to_string()) else {
        return Outcome::Failed(format!("{prefix} upload gave no id"));
    };
    // 202 = still processing: wait until the media has a url (max ~5 min).
    if st == 202 || v["url"].is_null() {
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            if let Ok(r) = client.get(format!("{inst}/api/v1/media/{mid}")).bearer_auth(&token).send().await {
                if r.status().as_u16() == 200 {
                    let m: serde_json::Value = r.json().await.unwrap_or_default();
                    if !m["url"].is_null() { break; }
                }
            }
        }
    }
    let status: String = caption.chars().take(500).collect();
    let r = match client.post(format!("{inst}/api/v1/statuses")).bearer_auth(&token)
        .header("Idempotency-Key", format!("{}-{}", job.id, prefix))
        .form(&[("status", status.as_str()), ("media_ids[]", mid.as_str()), ("visibility", "public")]).send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("{prefix} post failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    if st >= 300 { return http_outcome(&format!("{prefix} post"), st, &text); }
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    Outcome::Posted(v["url"].as_str().unwrap_or("posted").to_string())
}

// ------------------------------------------------------------------ Tumblr --

fn pct(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

/// OAuth 1.0a header (HMAC-SHA1). Body is multipart, so only the oauth_* values are signed.
pub fn oauth1_header(method: &str, url: &str, ck: &str, cs: &str, tk: &str, ts: &str, nonce: &str, time: &str) -> String {
    use hmac::{Hmac, Mac};
    let mut params = vec![
        ("oauth_consumer_key", ck.to_string()),
        ("oauth_nonce", nonce.to_string()),
        ("oauth_signature_method", "HMAC-SHA1".to_string()),
        ("oauth_timestamp", time.to_string()),
        ("oauth_token", tk.to_string()),
        ("oauth_version", "1.0".to_string()),
    ];
    params.sort();
    let joined = params.iter().map(|(k, v)| format!("{}={}", pct(k), pct(v))).collect::<Vec<_>>().join("&");
    let base = format!("{}&{}&{}", method, pct(url), pct(&joined));
    let key = format!("{}&{}", pct(cs), pct(ts));
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key.as_bytes()).expect("hmac key");
    mac.update(base.as_bytes());
    use base64::Engine;
    let sig = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    params.push(("oauth_signature", sig));
    format!("OAuth {}", params.iter().map(|(k, v)| format!("{}=\"{}\"", pct(k), pct(v))).collect::<Vec<_>>().join(", "))
}

/// Tumblr NPF video post: TUMBLR_BLOG_<SHOP> (name.tumblr.com) + consumer key/secret + token/secret.
pub async fn tumblr(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str, link: &str) -> Outcome {
    let s = upper(&job.shop);
    let keys = ["TUMBLR_BLOG", "TUMBLR_CONSUMER_KEY", "TUMBLR_CONSUMER_SECRET", "TUMBLR_TOKEN", "TUMBLR_TOKEN_SECRET"];
    let vals: Vec<Option<String>> = keys.iter().map(|k| env(&format!("{k}_{s}"))).collect();
    if vals.iter().any(|v| v.is_none()) {
        return Outcome::NotConfigured(format!("TUMBLR_*_{s} not set"));
    }
    let v: Vec<String> = vals.into_iter().map(|x| x.unwrap()).collect();
    let bytes = match read(video) { Ok(b) => b, Err(o) => return o };
    let tags: Vec<String> = crate::publish::search_tags(job, 10, 400);
    let body = serde_json::json!({
        "content": [
            {"type": "video", "media": {"type": "video/mp4", "identifier": "v1"}},
            {"type": "text", "text": caption.chars().take(2000).collect::<String>()},
            {"type": "link", "url": link, "title": job.title}
        ],
        "tags": tags.join(","),
        "state": "published"
    });
    let url = format!("https://api.tumblr.com/v2/blog/{}/posts", v[0]);
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let time = chrono::Utc::now().timestamp().to_string();
    let auth = oauth1_header("POST", &url, &v[1], &v[2], &v[3], &v[4], &nonce, &time);
    let form = reqwest::multipart::Form::new()
        .part("json", reqwest::multipart::Part::text(body.to_string()).mime_str("application/json").expect("mime"))
        .part("v1", video_part(bytes));
    let r = match client.post(&url).header("Authorization", auth).multipart(form)
        .timeout(std::time::Duration::from_secs(600)).send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Tumblr upload failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    if st >= 300 { return http_outcome("Tumblr", st, &text); }
    let j: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    Outcome::Posted(format!("tumblr:{}", j["response"]["id_string"].as_str().or(j["response"]["id"].as_str()).unwrap_or("ok")))
}

// ------------------------------------------------------------- Dailymotion --

/// Dailymotion private API key (client_credentials on partner.api.dailymotion.com):
/// DAILYMOTION_API_KEY_<SHOP>, DAILYMOTION_API_SECRET_<SHOP>, DAILYMOTION_USERNAME_<SHOP>.
pub async fn dailymotion(client: &reqwest::Client, job: &PublishJob, video: &Path, caption: &str) -> Outcome {
    let s = upper(&job.shop);
    let (Some(key), Some(secret), Some(user)) = (
        env(&format!("DAILYMOTION_API_KEY_{s}")), env(&format!("DAILYMOTION_API_SECRET_{s}")), env(&format!("DAILYMOTION_USERNAME_{s}")),
    ) else {
        return Outcome::NotConfigured(format!("DAILYMOTION_*_{s} not set"));
    };
    // This PC's network cannot reach partner.api.dailymotion.com, so calls can go through
    // our Cloudflare Worker (cloud/dm-relay): DAILYMOTION_RELAY + DAILYMOTION_RELAY_KEY.
    let relay = env("DAILYMOTION_RELAY");
    let rkey = env("DAILYMOTION_RELAY_KEY").unwrap_or_default();
    let base = match &relay { Some(r) => format!("{}/p", r.trim_end_matches('/')), None => "https://partner.api.dailymotion.com".to_string() };
    let tok = match client.post(format!("{base}/oauth/v1/token")).header("X-Relay-Key", &rkey)
        .form(&[("grant_type", "client_credentials"), ("client_id", key.as_str()), ("client_secret", secret.as_str()), ("scope", "manage_videos")])
        .send().await {
        Ok(r) => { let st = r.status().as_u16(); let t = r.text().await.unwrap_or_default(); if st >= 300 { return http_outcome("Dailymotion token", st, &t); } t }
        Err(e) => return Outcome::Retry(format!("Dailymotion token failed: {}", e.without_url())),
    };
    let tok: serde_json::Value = serde_json::from_str(&tok).unwrap_or_default();
    let Some(token) = tok["access_token"].as_str().map(|x| x.to_string()) else {
        return Outcome::Failed("Dailymotion gave no token".into());
    };
    // 1. where to upload
    let up: serde_json::Value = match client.get(format!("{base}/rest/file/upload")).header("X-Relay-Key", &rkey).bearer_auth(&token).send().await {
        Ok(r) => r.json().await.unwrap_or_default(),
        Err(e) => return Outcome::Retry(format!("Dailymotion upload url failed: {}", e.without_url())),
    };
    let Some(upload_url) = up["upload_url"].as_str() else {
        return Outcome::Failed(format!("Dailymotion upload url missing: {}", up));
    };
    let bytes = match read(video) { Ok(b) => b, Err(o) => return o };
    let form = reqwest::multipart::Form::new().part("file", video_part(bytes));
    let upload_to = match &relay {
        Some(r) => format!("{}/u?to={}", r.trim_end_matches('/'), urlencoding::encode(upload_url)),
        None => upload_url.to_string(),
    };
    let file: serde_json::Value = match client.post(&upload_to).header("X-Relay-Key", &rkey).multipart(form).timeout(std::time::Duration::from_secs(600)).send().await {
        Ok(r) => r.json().await.unwrap_or_default(),
        Err(e) => return Outcome::Retry(format!("Dailymotion upload failed: {}", e.without_url())),
    };
    let Some(file_url) = file["url"].as_str() else {
        return Outcome::Failed(format!("Dailymotion upload gave no url: {}", file));
    };
    // 2. create + publish the video on the shop's channel
    let title: String = job.title.chars().take(255).collect();
    let desc: String = caption.chars().take(3000).collect();
    let tags: String = crate::publish::search_tags(job, 10, 400).join(",");
    let r = match client.post(format!("{base}/rest/user/{user}/videos")).header("X-Relay-Key", &rkey).bearer_auth(&token)
        .form(&[("url", file_url), ("title", title.as_str()), ("description", desc.as_str()), ("tags", tags.as_str()),
                ("channel", "lifestyle"), ("published", "true"), ("is_created_for_kids", "false")])
        .send().await {
        Ok(r) => r,
        Err(e) => return Outcome::Retry(format!("Dailymotion create failed: {}", e.without_url())),
    };
    let st = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    if st >= 300 { return http_outcome("Dailymotion create", st, &text); }
    let j: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    Outcome::Posted(format!("https://www.dailymotion.com/video/{}", j["id"].as_str().unwrap_or("?")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn oauth1_header_has_signature() {
        let h = super::oauth1_header("POST", "https://api.tumblr.com/v2/blog/x.tumblr.com/posts", "ck", "cs", "tk", "ts", "n", "1");
        assert!(h.starts_with("OAuth ") && h.contains("oauth_signature=\"") && h.contains("HMAC-SHA1"));
    }
}
