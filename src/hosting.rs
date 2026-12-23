// =============================================================================
// hosting.rs - the video/file store: Hugging Face dataset (main) + Backblaze B2 (backup copy).
// (3 Dec 2026: the old Cloudflare R2 uploader was removed; it was dormant since 24 Nov.)
// =============================================================================

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Percent-encode an object key for the URL path (keeps "/").
fn encode_key(key: &str) -> String {
    key.split('/').map(|p| urlencoding::encode(p).into_owned()).collect::<Vec<_>>().join("/")
}

// -----------------------------------------------------------------------------
// Backblaze B2 (free 10 GB, PRIVATE bucket works). Instagram fetches the video
// from a signed link that expires, so the bucket never has to be public (a public
// bucket needs a card). Needs in secrets.env: B2_KEY_ID, B2_APPLICATION_KEY,
// B2_BUCKET_NAME, B2_BUCKET_ID.
// -----------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct B2 {
    pub key_id: String,
    pub app_key: String,
    pub bucket_name: String,
    pub bucket_id: String,
    /// Fallback store (HF_STORE_REPO): used when a B2 call fails, or alone when B2 keys are missing.
    pub hf: Option<crate::hf_store::HfStore>,
}

impl B2 {
    /// Backblaze only, ignoring HF_STORE_REPO (used to copy old files across).
    pub fn b2_only_from_env() -> Option<B2> {
        Some(B2 {
            hf: None,
            key_id: env("B2_KEY_ID")?,
            app_key: env("B2_APPLICATION_KEY")?,
            bucket_name: env("B2_BUCKET_NAME")?,
            bucket_id: env("B2_BUCKET_ID")?,
        })
    }

    /// Backblaze B2 is the main store; the Hugging Face dataset (HF_STORE_REPO) is the fallback.
    /// With no B2 keys the Hugging Face store is used alone (key_id stays empty).
    pub fn from_env() -> Option<B2> {
        let hf = crate::hf_store::HfStore::from_env();
        match (env("B2_KEY_ID"), env("B2_APPLICATION_KEY"), env("B2_BUCKET_NAME"), env("B2_BUCKET_ID")) {
            (Some(key_id), Some(app_key), Some(bucket_name), Some(bucket_id)) => Some(B2 { key_id, app_key, bucket_name, bucket_id, hf }),
            _ => hf.map(|h| B2 { key_id: String::new(), app_key: String::new(), bucket_name: h.repo.clone(), bucket_id: String::new(), hf: Some(h) }),
        }
    }

    /// True when only the Hugging Face store is available.
    fn hf_only(&self) -> bool {
        self.key_id.is_empty() && self.hf.is_some()
    }
}

/// Pure helper (tested): the signed download link.
pub fn b2_signed_link(download_url: &str, bucket: &str, key: &str, token: &str) -> String {
    format!(
        "{}/file/{}/{}?Authorization={}",
        download_url.trim_end_matches('/'),
        bucket,
        encode_key(key),
        urlencoding::encode(token)
    )
}

async fn b2_json(resp: reqwest::Response, what: &str) -> Result<serde_json::Value, String> {
    let st = resp.status();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if st.is_success() {
        Ok(v)
    } else {
        Err(format!("B2 {} answered {}: {}", what, st.as_u16(), v["message"].as_str().unwrap_or("no message")))
    }
}

#[derive(Clone)]
struct B2Session {
    api_url: String,
    download_url: String,
    token: String,
}

/// Unix time until which B2 is skipped because its daily transaction cap was hit (0 = not capped).
static B2_CAPPED_UNTIL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
/// One login reused for a while: every B2 call used to log in first, and each login counts
/// against the daily transaction cap. (key id, valid until unix time, session)
static B2_SESSION: std::sync::Mutex<Option<(String, i64, B2Session)>> = std::sync::Mutex::new(None);
const B2_SESSION_SECS: i64 = 30 * 60;
const B2_CAP_PAUSE_SECS: i64 = 15 * 60;

/// Pure (tested): does this B2 error text mean the daily transaction cap was reached?
fn is_b2_cap_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("cap exceeded") || m.contains("transaction cap")
}

async fn b2_login(client: &reqwest::Client, b2: &B2) -> Result<B2Session, String> {
    use std::sync::atomic::Ordering;
    let now = chrono::Utc::now().timestamp();
    if now < B2_CAPPED_UNTIL.load(Ordering::Relaxed) {
        return Err("B2 skipped: its daily transaction cap was reached a few minutes ago (using the fallback store)".to_string());
    }
    if let Ok(g) = B2_SESSION.lock() {
        if let Some((k, until, s)) = g.as_ref() {
            if *k == b2.key_id && now < *until {
                return Ok(s.clone());
            }
        }
    }
    match b2_login_fresh(client, b2).await {
        Ok(s) => {
            if let Ok(mut g) = B2_SESSION.lock() {
                *g = Some((b2.key_id.clone(), now + B2_SESSION_SECS, s.clone()));
            }
            Ok(s)
        }
        Err(e) => {
            if is_b2_cap_error(&e) {
                B2_CAPPED_UNTIL.store(now + B2_CAP_PAUSE_SECS, Ordering::Relaxed);
            }
            Err(e)
        }
    }
}

async fn b2_login_fresh(client: &reqwest::Client, b2: &B2) -> Result<B2Session, String> {
    use base64::Engine;
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", b2.key_id, b2.app_key));
    let resp = client
        .get("https://api.backblazeb2.com/b2api/v3/b2_authorize_account")
        .header("Authorization", format!("Basic {}", basic))
        .send()
        .await
        .map_err(|e| format!("B2 login failed: {}", e.without_url()))?;
    let v = b2_json(resp, "login").await?;
    let s = &v["apiInfo"]["storageApi"];
    Ok(B2Session {
        api_url: s["apiUrl"].as_str().ok_or("B2 login: no apiUrl")?.to_string(),
        download_url: s["downloadUrl"].as_str().ok_or("B2 login: no downloadUrl")?.to_string(),
        token: v["authorizationToken"].as_str().ok_or("B2 login: no token")?.to_string(),
    })
}

/// Cheap check used by check-keys.
async fn b2_check_b2(client: &reqwest::Client, b2: &B2) -> Result<String, String> {
    b2_login(client, b2).await?;
    Ok(format!("bucket '{}' reachable (private, signed links)", b2.bucket_name))
}

/// Upload a video and return a signed link that works for 24 hours.
async fn upload_b2_b2(client: &reqwest::Client, b2: &B2, path: &std::path::Path, key: &str) -> Result<String, String> {
    let s = b2_login(client, b2).await?;
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read video: {}", e))?;
    let resp = client
        .post(format!("{}/b2api/v3/b2_get_upload_url", s.api_url))
        .header("Authorization", &s.token)
        .json(&serde_json::json!({ "bucketId": b2.bucket_id }))
        .send()
        .await
        .map_err(|e| format!("B2 request failed: {}", e.without_url()))?;
    let u = b2_json(resp, "get_upload_url").await?;
    let upload_url = u["uploadUrl"].as_str().ok_or("B2: no uploadUrl")?;
    let upload_token = u["authorizationToken"].as_str().ok_or("B2: no upload token")?;
    let resp = client
        .post(upload_url)
        .header("Authorization", upload_token)
        .header("X-Bz-File-Name", encode_key(key))
        .header("Content-Type", "video/mp4")
        .header("X-Bz-Content-Sha1", "do_not_verify")
        .timeout(std::time::Duration::from_secs(600))
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("B2 upload failed: {}", e.without_url()))?;
    b2_json(resp, "upload").await?;
    let prefix = key.rsplit_once('/').map(|(a, _)| format!("{}/", a)).unwrap_or_default();
    let resp = client
        .post(format!("{}/b2api/v3/b2_get_download_authorization", s.api_url))
        .header("Authorization", &s.token)
        .json(&serde_json::json!({ "bucketId": b2.bucket_id, "fileNamePrefix": prefix, "validDurationInSeconds": 86400 }))
        .send()
        .await
        .map_err(|e| format!("B2 request failed: {}", e.without_url()))?;
    let a = b2_json(resp, "get_download_authorization").await?;
    let token = a["authorizationToken"].as_str().ok_or("B2: no download token")?;
    Ok(b2_signed_link(&s.download_url, &b2.bucket_name, key, token))
}

/// Upload raw bytes to B2 under `key` (no link returned).
#[allow(dead_code)]
async fn b2_put_bytes_b2(client: &reqwest::Client, b2: &B2, bytes: Vec<u8>, key: &str, content_type: &str) -> Result<(), String> {
    let s = b2_login(client, b2).await?;
    let resp = client
        .post(format!("{}/b2api/v3/b2_get_upload_url", s.api_url))
        .header("Authorization", &s.token)
        .json(&serde_json::json!({ "bucketId": b2.bucket_id }))
        .send()
        .await
        .map_err(|e| format!("B2 request failed: {}", e.without_url()))?;
    let u = b2_json(resp, "get_upload_url").await?;
    let upload_url = u["uploadUrl"].as_str().ok_or("B2: no uploadUrl")?;
    let upload_token = u["authorizationToken"].as_str().ok_or("B2: no upload token")?;
    let resp = client
        .post(upload_url)
        .header("Authorization", upload_token)
        .header("X-Bz-File-Name", encode_key(key))
        .header("Content-Type", content_type)
        .header("X-Bz-Content-Sha1", "do_not_verify")
        .timeout(std::time::Duration::from_secs(600))
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("B2 upload failed: {}", e.without_url()))?;
    b2_json(resp, "upload").await?;
    Ok(())
}

/// List every file name under `prefix` (follows pagination).
#[allow(dead_code)]
async fn b2_list_b2(client: &reqwest::Client, b2: &B2, prefix: &str) -> Result<Vec<String>, String> {
    let s = b2_login(client, b2).await?;
    let mut names = Vec::new();
    let mut start: Option<String> = None;
    loop {
        let mut body = serde_json::json!({ "bucketId": b2.bucket_id, "prefix": prefix, "maxFileCount": 1000 });
        if let Some(st) = &start {
            body["startFileName"] = serde_json::Value::String(st.clone());
        }
        let resp = client
            .post(format!("{}/b2api/v3/b2_list_file_names", s.api_url))
            .header("Authorization", &s.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("B2 list failed: {}", e.without_url()))?;
        let v = b2_json(resp, "list_file_names").await?;
        for f in v["files"].as_array().cloned().unwrap_or_default() {
            if let Some(n) = f["fileName"].as_str() {
                names.push(n.to_string());
            }
        }
        match v["nextFileName"].as_str() {
            Some(n) => start = Some(n.to_string()),
            None => break,
        }
    }
    Ok(names)
}

/// Download a file's bytes from B2.
#[allow(dead_code)]
async fn b2_get_b2(client: &reqwest::Client, b2: &B2, key: &str) -> Result<Vec<u8>, String> {
    let s = b2_login(client, b2).await?;
    let resp = client
        .get(format!("{}/file/{}/{}", s.download_url.trim_end_matches('/'), b2.bucket_name, encode_key(key)))
        .header("Authorization", &s.token)
        .timeout(std::time::Duration::from_secs(600))
        .send()
        .await
        .map_err(|e| format!("B2 download failed: {}", e.without_url()))?;
    let st = resp.status();
    if !st.is_success() {
        return Err(format!("B2 download answered {}", st.as_u16()));
    }
    let b = resp.bytes().await.map_err(|e| format!("B2 download failed: {}", e.without_url()))?;
    Ok(b.to_vec())
}

/// Delete every version of the file named exactly `key`. Returns how many versions were deleted.
#[allow(dead_code)]
async fn b2_delete_b2(client: &reqwest::Client, b2: &B2, key: &str) -> Result<usize, String> {
    let s = b2_login(client, b2).await?;
    let resp = client
        .post(format!("{}/b2api/v3/b2_list_file_versions", s.api_url))
        .header("Authorization", &s.token)
        .json(&serde_json::json!({ "bucketId": b2.bucket_id, "prefix": key, "maxFileCount": 100 }))
        .send()
        .await
        .map_err(|e| format!("B2 request failed: {}", e.without_url()))?;
    let v = b2_json(resp, "list_file_versions").await?;
    let mut n = 0;
    for f in v["files"].as_array().cloned().unwrap_or_default() {
        let (Some(id), Some(name)) = (f["fileId"].as_str(), f["fileName"].as_str()) else { continue };
        if name != key {
            continue;
        }
        let resp = client
            .post(format!("{}/b2api/v3/b2_delete_file_version", s.api_url))
            .header("Authorization", &s.token)
            .json(&serde_json::json!({ "fileName": name, "fileId": id }))
            .send()
            .await
            .map_err(|e| format!("B2 delete failed: {}", e.without_url()))?;
        b2_json(resp, "delete_file_version").await?;
        n += 1;
    }
    Ok(n)
}

/// A signed download link for `key` that works for `seconds` seconds.
#[allow(dead_code)]
async fn b2_signed_link_for_b2(client: &reqwest::Client, b2: &B2, key: &str, seconds: i64) -> Result<String, String> {
    let s = b2_login(client, b2).await?;
    let resp = client
        .post(format!("{}/b2api/v3/b2_get_download_authorization", s.api_url))
        .header("Authorization", &s.token)
        .json(&serde_json::json!({ "bucketId": b2.bucket_id, "fileNamePrefix": key, "validDurationInSeconds": seconds }))
        .send()
        .await
        .map_err(|e| format!("B2 request failed: {}", e.without_url()))?;
    let a = b2_json(resp, "get_download_authorization").await?;
    let token = a["authorizationToken"].as_str().ok_or("B2: no download token")?;
    Ok(b2_signed_link(&s.download_url, &b2.bucket_name, key, token))
}

/// Delete B2 videos (and all their versions) older than `days` days. Returns how many were deleted.
async fn cleanup_b2_b2(client: &reqwest::Client, b2: &B2, days: i64) -> Result<usize, String> {
    let s = b2_login(client, b2).await?;
    let cutoff_ms = (chrono::Utc::now() - chrono::Duration::days(days)).timestamp_millis();
    let resp = client
        .post(format!("{}/b2api/v3/b2_list_file_versions", s.api_url))
        .header("Authorization", &s.token)
        .json(&serde_json::json!({ "bucketId": b2.bucket_id, "prefix": "sma/", "maxFileCount": 1000 }))
        .send()
        .await
        .map_err(|e| format!("B2 request failed: {}", e.without_url()))?;
    let v = b2_json(resp, "list_file_versions").await?;
    let mut n = 0;
    for f in v["files"].as_array().cloned().unwrap_or_default() {
        if f["uploadTimestamp"].as_i64().unwrap_or(i64::MAX) >= cutoff_ms {
            continue;
        }
        let (Some(id), Some(name)) = (f["fileId"].as_str(), f["fileName"].as_str()) else { continue };
        let r = client
            .post(format!("{}/b2api/v3/b2_delete_file_version", s.api_url))
            .header("Authorization", &s.token)
            .json(&serde_json::json!({ "fileName": name, "fileId": id }))
            .send()
            .await;
        if matches!(r, Ok(ref x) if x.status().is_success()) {
            n += 1;
        }
    }
    Ok(n)
}

// ---- B2 first, Hugging Face as the fallback (the *_b2 functions above are B2 only) ----

/// Files whose content changes after the first write (status updates).
pub fn is_mutable(key: &str) -> bool {
    key.starts_with("slots/") || key.starts_with("posted/")
}

/// Pure (tested): is this slot state or post record in a final state that never changes again?
/// Anything unreadable or still in progress counts as not settled (both stores are then read).
pub fn is_settled(b: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(b) else { return false };
    matches!(
        v.get("status").and_then(|s| s.as_str()),
        Some("posted" | "done" | "dry" | "skipped" | "expired" | "check-by-hand")
    )
}

fn updated_at(b: &[u8]) -> Option<chrono::DateTime<chrono::Utc>> {
    let v: serde_json::Value = serde_json::from_slice(b).ok()?;
    chrono::DateTime::parse_from_rfc3339(v.get("updated_at")?.as_str()?).ok().map(|t| t.with_timezone(&chrono::Utc))
}

/// Pure helper (tested): of two copies of a JSON file, the one with the later `updated_at`
/// (the first one when equal or unreadable).
pub fn newer_json(a: Vec<u8>, b: Vec<u8>) -> Vec<u8> {
    match (updated_at(&a), updated_at(&b)) {
        (Some(x), Some(y)) if y > x => b,
        (None, Some(_)) => b,
        _ => a,
    }
}

/// One-time repair: make Hugging Face hold the newest copy of every slot state and post record.
pub async fn store_sync(client: &reqwest::Client, b2: &B2) -> Result<String, String> {
    let h = b2.hf.as_ref().ok_or("no Hugging Face store set")?;
    if b2.key_id.is_empty() {
        return Ok("only Hugging Face is set; nothing to sync".into());
    }
    let (mut same, mut copied, mut failed) = (0, 0, Vec::new());
    for prefix in ["slots/", "posted/"] {
        for key in b2_list(client, b2, prefix).await? {
            let best = match b2_get(client, b2, &key).await {
                Ok(b) => b,
                Err(e) => {
                    failed.push(format!("{}: {}", key, e));
                    continue;
                }
            };
            let in_hf = crate::hf_store::get(client, h, &key).await.ok();
            if in_hf.as_deref() == Some(best.as_slice()) {
                same += 1;
                continue;
            }
            match crate::hf_store::put(client, h, best, &key).await {
                Ok(()) => copied += 1,
                Err(e) => failed.push(format!("{}: {}", key, e)),
            }
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        }
    }
    let mut out = format!("{} already up to date, {} copied to Hugging Face", same, copied);
    if !failed.is_empty() {
        out.push_str(&format!(", {} failed: {}", failed.len(), failed.iter().take(5).cloned().collect::<Vec<_>>().join("; ")));
    }
    Ok(out)
}

#[test]
fn newer_json_keeps_latest_update() {
    let old = br#"{"status":"packed","updated_at":"2026-12-02T02:30:00+00:00"}"#.to_vec();
    let new = br#"{"status":"done","updated_at":"2026-12-02T05:24:00Z"}"#.to_vec();
    assert_eq!(newer_json(old.clone(), new.clone()), new);
    assert_eq!(newer_json(new.clone(), old.clone()), new);
    assert_eq!(newer_json(b"x".to_vec(), new.clone()), new);
}

#[test]
fn settled_states_skip_the_b2_read() {
    assert!(is_settled(br#"{"status":"posted","updated_at":"2026-12-02T05:24:00Z"}"#));
    assert!(is_settled(br#"{"status":"done"}"#));
    assert!(is_settled(br#"{"status":"check-by-hand"}"#));
    assert!(!is_settled(br#"{"status":"posting"}"#));
    assert!(!is_settled(br#"{"status":"retry"}"#));
    assert!(!is_settled(br#"{"status":"making"}"#));
    assert!(!is_settled(br#"{"status":"packed"}"#));
    assert!(!is_settled(br#"{"status":"failed"}"#));
    assert!(!is_settled(b"not json"));
    assert!(!is_settled(br#"{"no_status":1}"#));
}

fn both(a: String, b: String) -> String {
    format!("B2: {}; HF: {}", a, b)
}

pub async fn b2_check(client: &reqwest::Client, b2: &B2) -> Result<String, String> {
    let hf_line = match &b2.hf {
        Some(h) => Some(crate::hf_store::list(client, h, "posted/").await.map(|v| format!("Hugging Face store {} OK ({} posted records)", h.repo, v.len()))),
        None => None,
    };
    if b2.hf_only() {
        return hf_line.unwrap_or_else(|| Err("no store configured".into()));
    }
    match (b2_check_b2(client, b2).await, hf_line) {
        (Ok(a), Some(Ok(b))) => Ok(format!("{}; fallback: {}", a, b)),
        (Ok(a), Some(Err(e))) => Ok(format!("{}; fallback BROKEN: {}", a, e)),
        (Ok(a), None) => Ok(a),
        (Err(e), Some(Ok(b))) => Ok(format!("B2 DOWN ({}); running on fallback: {}", e, b)),
        (Err(e), Some(Err(e2))) => Err(both(e, e2)),
        (Err(e), None) => Err(e),
    }
}

/// Upload a video and return a link that works for 24 hours.
pub async fn upload_b2(client: &reqwest::Client, b2: &B2, path: &std::path::Path, key: &str) -> Result<String, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read video: {}", e))?;
        crate::hf_store::put(client, h, bytes, key).await?;
        return crate::hf_store::public_link(h, key).await;
    }
    match upload_b2_b2(client, b2, path, key).await {
        Ok(v) => Ok(v),
        Err(e) => match &b2.hf {
            Some(h) => {
                crate::logger::warn(&format!("storage: B2 upload of {} failed ({}); using Hugging Face", key, e));
                let bytes = std::fs::read(path).map_err(|e| format!("cannot read video: {}", e))?;
                crate::hf_store::put(client, h, bytes, key).await.map_err(|e2| both(e.clone(), e2))?;
                crate::hf_store::public_link(h, key).await.map_err(|e2| both(e, e2))
            }
            None => Err(e),
        },
    }
}

#[allow(dead_code)]
pub async fn b2_put_bytes(client: &reqwest::Client, b2: &B2, bytes: Vec<u8>, key: &str, content_type: &str) -> Result<(), String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::put(client, h, bytes, key).await;
    }
    // Hugging Face is the main store (no daily cap); B2 keeps a backup copy (uploads are free).
    if let Some(h) = &b2.hf {
        let main = crate::hf_store::put(client, h, bytes.clone(), key).await;
        let backup = b2_put_bytes_b2(client, b2, bytes, key, content_type).await;
        return match (main, backup) {
            (Ok(()), _) => Ok(()),
            (Err(e), Ok(())) => {
                crate::logger::warn(&format!("storage: Hugging Face write of {} failed ({}); kept in B2", key, e));
                Ok(())
            }
            (Err(e), Err(e2)) => Err(both(e2, e)),
        };
    }
    b2_put_bytes_b2(client, b2, bytes, key, content_type).await
}

/// Names under `prefix` from both stores (a file may live in either).
#[allow(dead_code)]
pub async fn b2_list(client: &reqwest::Client, b2: &B2, prefix: &str) -> Result<Vec<String>, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::list(client, h, prefix).await;
    }
    let a = b2_list_b2(client, b2, prefix).await;
    let Some(h) = &b2.hf else { return a };
    let b = crate::hf_store::list(client, h, prefix).await;
    match (a, b) {
        (Ok(mut x), Ok(y)) => {
            for n in y {
                if !x.contains(&n) {
                    x.push(n);
                }
            }
            Ok(x)
        }
        (Ok(x), Err(_)) => Ok(x),
        (Err(_), Ok(y)) => Ok(y),
        (Err(e), Err(e2)) => Err(both(e, e2)),
    }
}

/// Like `b2_list`, but for the double-post guard (`posted/`). `b2_list` quietly accepts the
/// answer of one store when the other fails, so records that live only in the failed store
/// would look "not posted" and a video could go out twice. Here that is an error (the run stops
/// and the next one tries again), except when B2 only hit its daily cap: then every new write
/// went to Hugging Face and the Hugging Face list is the full picture.
pub async fn b2_list_checked(client: &reqwest::Client, b2: &B2, prefix: &str) -> Result<Vec<String>, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::list(client, h, prefix).await;
    }
    let a = b2_list_b2(client, b2, prefix).await;
    let Some(h) = &b2.hf else { return a };
    let b = crate::hf_store::list(client, h, prefix).await;
    match (a, b) {
        (Ok(mut x), Ok(y)) => {
            for n in y {
                if !x.contains(&n) {
                    x.push(n);
                }
            }
            Ok(x)
        }
        (Err(e), Ok(y)) if is_b2_cap_error(&e) => Ok(y),
        (Ok(_), Err(e)) => Err(format!("Hugging Face list of {} failed, so nothing is posted this run (avoids double posts): {}", prefix, e)),
        (Err(e), Ok(_)) => Err(format!("B2 list of {} failed (not the daily cap), so nothing is posted this run (avoids double posts): {}", prefix, e)),
        (Err(e), Err(e2)) => Err(both(e, e2)),
    }
}

/// Strict Beauty YouTube footage history: a missing replica could hide an earlier clip.
pub async fn list_youtube_footage_history(client: &reqwest::Client, b2: &B2, prefix: &str) -> Result<Vec<String>, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::list(client, h, prefix).await;
    }
    let mut names = b2_list_b2(client, b2, prefix).await?;
    if let Some(h) = &b2.hf {
        names.extend(crate::hf_store::list(client, h, prefix).await?);
    }
    names.sort();
    names.dedup();
    Ok(names)
}

#[allow(dead_code)]
pub async fn b2_get(client: &reqwest::Client, b2: &B2, key: &str) -> Result<Vec<u8>, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::get(client, h, key).await;
    }
    // Hugging Face first (no daily cap); B2 only for files that exist only there.
    if let Some(h) = &b2.hf {
        // Slot states and post records change over time and may have a newer copy in B2
        // (written while B2 was the main store): read both, keep the newer one.
        // A finished state (posted, done, ...) never changes again, so the Hugging Face copy is
        // enough and B2 is not read. Each B2 download counts against its daily Class B cap,
        // and reading every record from both stores on every run used up that cap daily.
        if is_mutable(key) && !b2.key_id.is_empty() {
            let a = crate::hf_store::get(client, h, key).await;
            if let Ok(x) = &a {
                if is_settled(x) {
                    return Ok(x.clone());
                }
            }
            let b = b2_get_b2(client, b2, key).await;
            return match (a, b) {
                (Ok(x), Ok(y)) => Ok(newer_json(x, y)),
                (Ok(x), Err(_)) => Ok(x),
                (Err(_), Ok(y)) => Ok(y),
                (Err(e2), Err(e)) => Err(both(e, e2)),
            };
        }
        return match crate::hf_store::get(client, h, key).await {
            Ok(v) => Ok(v),
            Err(e2) => b2_get_b2(client, b2, key).await.map_err(|e| both(e, e2)),
        };
    }
    b2_get_b2(client, b2, key).await
}

/// Deletes the file from both stores (best effort on the fallback).
#[allow(dead_code)]
pub async fn b2_delete(client: &reqwest::Client, b2: &B2, key: &str) -> Result<usize, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::delete(client, h, key).await;
    }
    let a = b2_delete_b2(client, b2, key).await;
    let Some(h) = &b2.hf else { return a };
    let b = crate::hf_store::delete(client, h, key).await;
    match (a, b) {
        (Ok(x), Ok(y)) => Ok(x + y),
        (Ok(x), Err(_)) => Ok(x),
        (Err(_), Ok(y)) => Ok(y),
        (Err(e), Err(e2)) => Err(both(e, e2)),
    }
}

#[allow(dead_code)]
pub async fn b2_signed_link_for(client: &reqwest::Client, b2: &B2, key: &str, seconds: i64) -> Result<String, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::public_link(h, key).await;
    }
    match b2_signed_link_for_b2(client, b2, key, seconds).await {
        Ok(v) => Ok(v),
        Err(e) => match &b2.hf {
            Some(h) => crate::hf_store::public_link(h, key).await.map_err(|e2| both(e, e2)),
            None => Err(e),
        },
    }
}

pub async fn cleanup_b2(client: &reqwest::Client, b2: &B2, days: i64) -> Result<usize, String> {
    if let (true, Some(h)) = (b2.hf_only(), &b2.hf) {
        return crate::hf_store::cleanup(client, h, days).await;
    }
    let a = cleanup_b2_b2(client, b2, days).await;
    let Some(h) = &b2.hf else { return a };
    let b = crate::hf_store::cleanup(client, h, days).await;
    match (a, b) {
        (Ok(x), Ok(y)) => Ok(x + y),
        (Ok(x), Err(_)) => Ok(x),
        (Err(_), Ok(y)) => Ok(y),
        (Err(e), Err(e2)) => Err(both(e, e2)),
    }
}

/// Pure (tested): the `videos/` files that are safe to delete. A video is only listed when it has
/// at least one schedule file (`schedule/<shop>/<YYYY-MM-DD>/<video id>.json`) and the NEWEST of
/// them is more than `days` days old. Videos with no schedule file are never listed.
pub fn old_video_keys(videos: &[String], schedule: &[String], today: chrono::NaiveDate, days: i64) -> Vec<String> {
    let cutoff = today - chrono::Duration::days(days);
    let mut newest: std::collections::HashMap<String, chrono::NaiveDate> = std::collections::HashMap::new();
    for k in schedule {
        let parts: Vec<&str> = k.split('/').collect();
        if parts.len() != 4 || parts[0] != "schedule" {
            continue;
        }
        let Ok(day) = chrono::NaiveDate::parse_from_str(parts[2], "%Y-%m-%d") else { continue };
        let Some(id) = parts[3].strip_suffix(".json") else { continue };
        let e = newest.entry(id.to_string()).or_insert(day);
        if day > *e {
            *e = day;
        }
    }
    videos
        .iter()
        .filter(|k| {
            let Some(file) = k.strip_prefix("videos/") else { return false };
            if file.contains('/') {
                return false;
            }
            let id = file.split('.').next().unwrap_or("");
            newest.get(id).map(|d| *d < cutoff).unwrap_or(false)
        })
        .cloned()
        .collect()
}

/// Delete videos that were scheduled more than `days` days ago (both stores). With `apply` false
/// nothing is deleted and the answer lists what would go. Only `videos/` is touched: the small
/// `posted/`, `schedule/` and `slots/` records stay (they stop double posts).
pub async fn cleanup_store(client: &reqwest::Client, b2: &B2, days: i64, apply: bool) -> Result<Vec<String>, String> {
    if days < 3 {
        return Err("store-cleanup: days must be 3 or more (posts can go out a day or two after a video is made)".into());
    }
    let today = chrono::Utc::now().date_naive();
    let schedule = b2_list(client, b2, "schedule/").await?;
    let mut out = Vec::new();
    // Backblaze side
    if !b2.hf_only() {
        match b2_list_b2(client, b2, "videos/").await {
            Ok(vids) => {
                for k in old_video_keys(&vids, &schedule, today, days) {
                    if apply {
                        match b2_delete_b2(client, b2, &k).await {
                            Ok(n) => out.push(format!("B2 deleted {} ({} version(s))", k, n)),
                            Err(e) => out.push(format!("B2 could not delete {}: {}", k, e)),
                        }
                    } else {
                        out.push(format!("B2 would delete {}", k));
                    }
                }
            }
            Err(e) => out.push(format!("B2 not checked: {}", e)),
        }
    }
    // Hugging Face side: one commit per 100 files (HF allows 128 commits an hour).
    if let Some(h) = &b2.hf {
        match crate::hf_store::list(client, h, "videos/").await {
            Ok(vids) => {
                let old = old_video_keys(&vids, &schedule, today, days);
                if apply {
                    for chunk in old.chunks(100) {
                        match crate::hf_store::delete_many(client, h, chunk).await {
                            Ok(n) => out.push(format!("HF deleted {} file(s)", n)),
                            Err(e) => out.push(format!("HF could not delete {} file(s): {}", chunk.len(), e)),
                        }
                    }
                } else {
                    for k in old {
                        out.push(format!("HF would delete {}", k));
                    }
                }
            }
            Err(e) => out.push(format!("HF not checked: {}", e)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod b2_tests {
    use super::*;

    #[test]
    fn detects_the_cap_message() {
        assert!(is_b2_cap_error("B2 login answered 403: Transaction cap exceeded, see the Caps & Alerts page"));
        assert!(is_b2_cap_error("B2 skipped: its daily transaction cap was reached a few minutes ago (using the fallback store)"));
        assert!(!is_b2_cap_error("B2 login answered 401: bad_auth_token"));
        assert!(!is_b2_cap_error("B2 login failed: error sending request"));
    }

    #[test]
    fn only_old_scheduled_videos_are_listed() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
        let videos: Vec<String> = ["videos/old.mp4", "videos/old.json", "videos/new.mp4", "videos/two.mp4", "videos/unknown.mp4", "videos/sub/x.mp4"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let schedule: Vec<String> = [
            "schedule/beauty/2026-11-25/old.json",
            "schedule/beauty/2026-12-08/new.json",
            "schedule/beauty/2026-11-20/two.json",
            "schedule/parent/2026-12-09/two.json", // newest copy keeps it
            "schedule/beauty/bad-date/zzz.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let got = old_video_keys(&videos, &schedule, today, 7);
        assert_eq!(got, vec!["videos/old.mp4".to_string(), "videos/old.json".to_string()]);
    }

    #[test]
    fn signed_link_has_bucket_key_and_token() {
        let u = b2_signed_link("https://storage.example.invalid/", "bk", "sma/2026-11-24/a b.mp4", "t/k+1");
        assert_eq!(u, "https://storage.example.invalid/file/bk/sma/2026-11-24/a%20b.mp4?Authorization=t%2Fk%2B1");
    }
}
