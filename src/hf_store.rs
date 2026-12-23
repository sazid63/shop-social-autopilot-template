// Hugging Face dataset as the file store (replaces Backblaze B2 when HF_STORE_REPO is set).
// Same keys as B2: packs/..., schedule/..., posted/..., videos/...
// - small files: inline commit; videos and anything > 1 MB: LFS upload, then commit
// - read: /resolve/main/<key>; list: /api/datasets/<repo>/tree; delete: commit deletedFile
// - public link: the short-lived signed CDN address that /resolve redirects to
use sha2::Digest;

const HUB: &str = "https://huggingface.co";

#[derive(Clone, Debug)]
pub struct HfStore {
    pub repo: String,
    pub token: String,
}

impl HfStore {
    pub fn from_env() -> Option<HfStore> {
        let repo = std::env::var("HF_STORE_REPO").ok().filter(|s| !s.trim().is_empty())?;
        let token = std::env::var("HF_STORE_TOKEN").or_else(|_| std::env::var("HF_TOKEN")).ok().filter(|s| !s.trim().is_empty())?;
        Some(HfStore { repo: repo.trim().to_string(), token: token.trim().to_string() })
    }
}

fn enc_path(key: &str) -> String {
    key.split('/').map(|p| urlencoding::encode(p).into_owned()).collect::<Vec<_>>().join("/")
}

async fn ok_text(r: reqwest::Response, what: &str) -> Result<String, String> {
    let st = r.status();
    let t = r.text().await.unwrap_or_default();
    if st.is_success() {
        Ok(t)
    } else {
        Err(format!("HF {} answered {}: {}", what, st.as_u16(), t.chars().take(300).collect::<String>()))
    }
}

/// One commit with the given NDJSON operation lines (after the header).
async fn commit(client: &reqwest::Client, s: &HfStore, summary: &str, ops: Vec<serde_json::Value>) -> Result<(), String> {
    let mut body = serde_json::json!({"key": "header", "value": {"summary": summary}}).to_string();
    for op in ops {
        body.push('\n');
        body.push_str(&op.to_string());
    }
    let mut last = String::new();
    for attempt in 0..4 {
        let r = client
            .post(format!("{HUB}/api/datasets/{}/commit/main", s.repo))
            .bearer_auth(&s.token)
            .header("Content-Type", "application/x-ndjson")
            .body(body.clone())
            .timeout(std::time::Duration::from_secs(120))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => return Ok(()),
            // 409/412: someone else committed at the same moment; 429/5xx: busy. Wait and retry.
            Ok(r) if matches!(r.status().as_u16(), 409 | 412 | 429 | 500..=599) => last = ok_text(r, "commit").await.err().unwrap_or_default(),
            Ok(r) => return ok_text(r, "commit").await.map(|_| ()),
            Err(e) => last = format!("HF commit failed: {}", e.without_url()),
        }
        tokio::time::sleep(std::time::Duration::from_secs(2 << attempt)).await;
    }
    Err(last)
}

/// Upload bytes to the LFS store; returns the sha256 oid.
async fn lfs_upload(client: &reqwest::Client, s: &HfStore, bytes: &[u8]) -> Result<String, String> {
    let oid = hex::encode(sha2::Sha256::digest(bytes));
    let size = bytes.len();
    let r = client
        .post(format!("{HUB}/datasets/{}.git/info/lfs/objects/batch", s.repo))
        .bearer_auth(&s.token)
        .header("Accept", "application/vnd.git-lfs+json")
        .header("Content-Type", "application/vnd.git-lfs+json")
        .json(&serde_json::json!({
            "operation": "upload", "transfers": ["basic", "multipart"], "hash_algo": "sha256",
            "ref": {"name": "main"}, "objects": [{"oid": oid, "size": size}]
        }))
        .send()
        .await
        .map_err(|e| format!("HF lfs batch failed: {}", e.without_url()))?;
    let v: serde_json::Value = serde_json::from_str(&ok_text(r, "lfs batch").await?).unwrap_or_default();
    let obj = &v["objects"][0];
    if let Some(err) = obj["error"]["message"].as_str() {
        return Err(format!("HF lfs: {}", err));
    }
    let Some(up) = obj["actions"]["upload"].as_object() else { return Ok(oid) }; // already stored
    let href = up.get("href").and_then(|h| h.as_str()).ok_or("HF lfs: no upload href")?;
    let header = up.get("header").cloned().unwrap_or_default();
    if let Some(chunk) = header.get("chunk_size").and_then(|c| c.as_str().and_then(|x| x.parse::<usize>().ok()).or(c.as_u64().map(|x| x as usize))) {
        // multipart: header "00001".. are part URLs
        let mut parts = Vec::new();
        for (i, piece) in bytes.chunks(chunk.max(1)).enumerate() {
            let n = i + 1;
            let url = header.get(format!("{:05}", n)).and_then(|u| u.as_str()).ok_or(format!("HF lfs: no url for part {}", n))?;
            let r = client.put(url).body(piece.to_vec()).timeout(std::time::Duration::from_secs(600)).send().await
                .map_err(|e| format!("HF lfs part failed: {}", e.without_url()))?;
            let etag = r.headers().get("etag").and_then(|e| e.to_str().ok()).unwrap_or("").to_string();
            ok_text(r, "lfs part").await?;
            parts.push(serde_json::json!({"partNumber": n, "etag": etag}));
        }
        let r = client.post(href).bearer_auth(&s.token).json(&serde_json::json!({"oid": oid, "parts": parts})).send().await
            .map_err(|e| format!("HF lfs complete failed: {}", e.without_url()))?;
        ok_text(r, "lfs complete").await?;
    } else {
        let r = client.put(href).body(bytes.to_vec()).timeout(std::time::Duration::from_secs(600)).send().await
            .map_err(|e| format!("HF lfs upload failed: {}", e.without_url()))?;
        ok_text(r, "lfs upload").await?;
    }
    if let Some(verify) = obj["actions"]["verify"]["href"].as_str() {
        let r = client.post(verify).bearer_auth(&s.token).json(&serde_json::json!({"oid": oid, "size": size})).send().await
            .map_err(|e| format!("HF lfs verify failed: {}", e.without_url()))?;
        ok_text(r, "lfs verify").await?;
    }
    Ok(oid)
}

pub async fn put(client: &reqwest::Client, s: &HfStore, bytes: Vec<u8>, key: &str) -> Result<(), String> {
    use base64::Engine;
    let op = if bytes.len() > 1_000_000 || key.ends_with(".mp4") || key.ends_with(".png") || key.ends_with(".jpg") {
        let oid = lfs_upload(client, s, &bytes).await?;
        serde_json::json!({"key": "lfsFile", "value": {"path": key, "algo": "sha256", "oid": oid, "size": bytes.len()}})
    } else {
        serde_json::json!({"key": "file", "value": {"path": key, "encoding": "base64", "content": base64::engine::general_purpose::STANDARD.encode(&bytes)}})
    };
    commit(client, s, &format!("put {}", key), vec![op]).await
}

pub async fn get(client: &reqwest::Client, s: &HfStore, key: &str) -> Result<Vec<u8>, String> {
    let r = client
        .get(format!("{HUB}/datasets/{}/resolve/main/{}", s.repo, enc_path(key)))
        .bearer_auth(&s.token)
        .timeout(std::time::Duration::from_secs(600))
        .send()
        .await
        .map_err(|e| format!("HF get failed: {}", e.without_url()))?;
    if !r.status().is_success() {
        return Err(format!("HF get {} answered {}", key, r.status().as_u16()));
    }
    r.bytes().await.map(|b| b.to_vec()).map_err(|e| format!("HF get read failed: {}", e.without_url()))
}

/// All file keys starting with `prefix` (like B2 list).
pub async fn list(client: &reqwest::Client, s: &HfStore, prefix: &str) -> Result<Vec<String>, String> {
    let dir = match prefix.rfind('/') { Some(i) => &prefix[..i], None => "" };
    let mut url = format!("{HUB}/api/datasets/{}/tree/main/{}?recursive=true&expand=false", s.repo, enc_path(dir));
    let mut out = Vec::new();
    loop {
        let r = client.get(&url).bearer_auth(&s.token).send().await.map_err(|e| format!("HF list failed: {}", e.without_url()))?;
        if r.status().as_u16() == 404 {
            return Ok(out); // folder does not exist yet
        }
        let next = r.headers().get("link").and_then(|l| l.to_str().ok()).and_then(next_link);
        let v: serde_json::Value = serde_json::from_str(&ok_text(r, "list").await?).unwrap_or_default();
        for f in v.as_array().cloned().unwrap_or_default() {
            if f["type"] == "file" {
                if let Some(p) = f["path"].as_str() {
                    if p.starts_with(prefix) {
                        out.push(p.to_string());
                    }
                }
            }
        }
        match next {
            Some(n) => url = n,
            None => break,
        }
    }
    out.sort();
    Ok(out)
}

/// `<https://...>; rel="next"` -> the url.
pub fn next_link(h: &str) -> Option<String> {
    h.split(',').find(|p| p.contains("rel=\"next\"")).and_then(|p| {
        let a = p.find('<')? + 1;
        let b = p.find('>')?;
        Some(p[a..b].to_string())
    })
}

pub async fn delete_many(client: &reqwest::Client, s: &HfStore, keys: &[String]) -> Result<usize, String> {
    if keys.is_empty() {
        return Ok(0);
    }
    let ops = keys.iter().map(|k| serde_json::json!({"key": "deletedFile", "value": {"path": k}})).collect();
    commit(client, s, &format!("delete {} file(s)", keys.len()), ops).await?;
    Ok(keys.len())
}

pub async fn delete(client: &reqwest::Client, s: &HfStore, key: &str) -> Result<usize, String> {
    if list(client, s, key).await?.iter().any(|k| k == key) {
        delete_many(client, s, &[key.to_string()]).await
    } else {
        Ok(0)
    }
}

/// A link anyone can open for a short time (the CDN address /resolve redirects to).
pub async fn public_link(s: &HfStore, key: &str) -> Result<String, String> {
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())?;
    let r = c
        .get(format!("{HUB}/datasets/{}/resolve/main/{}", s.repo, enc_path(key)))
        .bearer_auth(&s.token)
        .send()
        .await
        .map_err(|e| format!("HF link failed: {}", e.without_url()))?;
    let loc = r.headers().get("location").and_then(|l| l.to_str().ok()).map(|l| l.to_string());
    match loc {
        Some(l) if l.starts_with("http") => Ok(l),
        Some(l) => Ok(format!("{HUB}{}", l)),
        None => Err(format!("HF link: no redirect for {} ({})", key, r.status().as_u16())),
    }
}

/// Delete files under `sma/` older than `days` (by the date folder in their name).
pub async fn cleanup(client: &reqwest::Client, s: &HfStore, days: i64) -> Result<usize, String> {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).date_naive();
    let old: Vec<String> = list(client, s, "sma/")
        .await?
        .into_iter()
        .filter(|k| {
            k.split('/').nth(1).and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).map(|d| d < cutoff).unwrap_or(false)
        })
        .collect();
    delete_many(client, s, &old).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_next_link() {
        let h = r#"<https://huggingface.co/api/x?cursor=abc>; rel="next""#;
        assert_eq!(super::next_link(h).as_deref(), Some("https://huggingface.co/api/x?cursor=abc"));
        assert_eq!(super::next_link(r#"<https://a>; rel="prev""#), None);
    }
    #[test]
    fn encodes_each_path_part() {
        assert_eq!(super::enc_path("sma/2026-11-24/a b.mp4"), "sma/2026-11-24/a%20b.mp4");
    }
}
