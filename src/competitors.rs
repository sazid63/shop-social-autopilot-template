// competitors.rs - weekly "what works for the channels we compete with": the newest Shorts
// of each competitor channel, ranked by views per day. The script writer gets the top hooks
// as patterns to learn from (never to copy).
//
// Competitor list = channels in `competitors.json` (owner can edit, committed) plus the
// channels behind the niche's most-viewed Shorts (found by hooks.rs, remembered in data/).
// YouTube Data API: YOUTUBE_API_KEY if set, else the shop's own YouTube login. Every call
// used here costs 1 unit of the free 10,000 a day (about 20 units a week per shop).
// If the API fails, yt-dlp (metadata only, never logged in) is tried. Any failure = no block.

use reqwest::Client;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CompetitorShort {
    pub title: String,
    pub channel: String,
    pub views: u64,
    pub per_day: u64,
}

fn root() -> std::path::PathBuf {
    crate::models::project_root().unwrap_or_default()
}

fn cache_path(shop_id: &str) -> std::path::PathBuf {
    root().join("data").join("hooks").join(format!("competitors-{}.json", shop_id))
}

fn found_path(shop_id: &str) -> std::path::PathBuf {
    root().join("data").join("hooks").join(format!("channels-{}.json", shop_id))
}

pub fn have_channels(shop_id: &str) -> bool {
    found_path(shop_id).exists()
}

/// hooks.rs calls this with the channels behind the niche's top Shorts.
pub fn remember_channels(shop_id: &str, ids: &[String]) {
    let path = found_path(shop_id);
    let mut have: Vec<String> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for id in ids {
        if !have.contains(id) {
            have.insert(0, id.clone());
        }
    }
    have.truncate(20);
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(&path, serde_json::to_string(&have).unwrap_or_default());
}

/// Channel ids or @handles from competitors.json {"beauty": [...], "parent": [...]}.
fn configured(shop_id: &str) -> Vec<String> {
    let v: serde_json::Value = std::fs::read(root().join("competitors.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    v[shop_id].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

/// Pure helper (tested): ISO 8601 duration like PT1M5S -> seconds.
pub fn iso_seconds(d: &str) -> u64 {
    let mut total = 0u64;
    let mut num = 0u64;
    let mut in_time = false;
    for c in d.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num = num * 10 + c.to_digit(10).unwrap() as u64,
            'H' => { total += num * 3600; num = 0; }
            'M' if in_time => { total += num * 60; num = 0; }
            'S' => { total += num; num = 0; }
            'D' => { total += num * 86_400; num = 0; }
            _ => num = 0,
        }
    }
    total
}

/// Pure helper (tested): views per day since publishing (at least 1 day).
pub fn per_day(views: u64, published: &str, now: chrono::DateTime<chrono::Utc>) -> u64 {
    let days = chrono::DateTime::parse_from_rfc3339(published)
        .map(|p| (now - p.with_timezone(&chrono::Utc)).num_days().max(1) as u64)
        .unwrap_or(30);
    views / days
}

enum Auth {
    Key(String),
    Token(String),
}

async fn api(client: &Client, auth: &Auth, path: &str, q: &[(&str, &str)]) -> Result<serde_json::Value, String> {
    let mut req = client.get(format!("https://www.googleapis.com/youtube/v3/{}", path)).query(q).timeout(Duration::from_secs(15));
    req = match auth {
        Auth::Key(k) => req.query(&[("key", k.as_str())]),
        Auth::Token(t) => req.bearer_auth(t),
    };
    let r = req.send().await.map_err(|e| e.without_url().to_string())?;
    let st = r.status().as_u16();
    let v: serde_json::Value = r.json().await.unwrap_or_default();
    if st >= 300 {
        return Err(format!("{} HTTP {}: {}", path, st, v["error"]["message"].as_str().unwrap_or("")));
    }
    Ok(v)
}

async fn auth_for(client: &Client, shop_id: &str) -> Result<Auth, String> {
    if let Ok(k) = std::env::var("YOUTUBE_API_KEY") {
        if k.trim().len() > 20 {
            return Ok(Auth::Key(k.trim().to_string()));
        }
    }
    crate::oauth::access_token(client, "youtube", shop_id).await.map(Auth::Token)
}

/// Channel list to study (max 8): configured first, then discovered; never our own channel.
fn channel_list(shop_id: &str) -> Vec<String> {
    let mut list = configured(shop_id);
    let found: Vec<String> = std::fs::read(found_path(shop_id)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for f in found {
        if !list.contains(&f) {
            list.push(f);
        }
    }
    let own = std::env::var(if shop_id == "beauty" { "YOUTUBE_CHANNEL_ID_BEAUTY" } else { "YOUTUBE_CHANNEL_ID_PARENT" }).unwrap_or_default();
    // Our own channel, by id and by @handle (competitors.json or discovery may list either).
    let handle = std::env::var(if shop_id == "beauty" { "YOUTUBE_HANDLE_BEAUTY" } else { "YOUTUBE_HANDLE_PARENT" }).unwrap_or_default();
    list.retain(|c| (handle.is_empty() || !c.eq_ignore_ascii_case(&handle)) && (own.is_empty() || c != &own));
    list.truncate(8);
    list
}

async fn via_api(client: &Client, shop_id: &str, channels: &[String]) -> Result<Vec<CompetitorShort>, String> {
    let auth = auth_for(client, shop_id).await?;
    // @handles -> channel ids (1 unit each).
    let mut ids: Vec<String> = Vec::new();
    for c in channels {
        if let Some(h) = c.strip_prefix('@') {
            let v = api(client, &auth, "channels", &[("part", "id"), ("forHandle", h)]).await?;
            if let Some(id) = v["items"][0]["id"].as_str() {
                ids.push(id.to_string());
            }
        } else {
            ids.push(c.clone());
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let joined = ids.join(",");
    let ch = api(client, &auth, "channels", &[("part", "snippet,contentDetails"), ("id", joined.as_str())]).await?;
    let mut video_ids: Vec<String> = Vec::new();
    for it in ch["items"].as_array().cloned().unwrap_or_default() {
        let Some(uploads) = it["contentDetails"]["relatedPlaylists"]["uploads"].as_str() else { continue };
        let pl = match api(client, &auth, "playlistItems", &[("part", "contentDetails"), ("playlistId", uploads), ("maxResults", "15")]).await {
            Ok(v) => v,
            Err(_) => continue,
        };
        for p in pl["items"].as_array().cloned().unwrap_or_default() {
            if let Some(v) = p["contentDetails"]["videoId"].as_str() {
                video_ids.push(v.to_string());
            }
        }
    }
    let now = chrono::Utc::now();
    let mut out = Vec::new();
    for chunk in video_ids.chunks(50) {
        let joined = chunk.join(",");
        let v = api(client, &auth, "videos", &[("part", "snippet,statistics,contentDetails"), ("id", joined.as_str())]).await?;
        for it in v["items"].as_array().cloned().unwrap_or_default() {
            let secs = iso_seconds(it["contentDetails"]["duration"].as_str().unwrap_or(""));
            let published = it["snippet"]["publishedAt"].as_str().unwrap_or("");
            let age_days = chrono::DateTime::parse_from_rfc3339(published).map(|p| (now - p.with_timezone(&chrono::Utc)).num_days()).unwrap_or(999);
            if secs == 0 || secs > 180 || age_days > 60 {
                continue;
            }
            let views: u64 = it["statistics"]["viewCount"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
            let raw = it["snippet"]["title"].as_str().unwrap_or("");
            let channel = it["snippet"]["channelTitle"].as_str().unwrap_or("");
            let title = crate::hooks::clean_title(raw);
            // English only (title and channel name), like the niche search in hooks.rs.
            if title.len() < 8 || !crate::hooks::mostly_english(raw.split('#').next().unwrap_or("")) || !crate::hooks::mostly_english(channel) || raw.contains("Hindi") {
                continue;
            }
            out.push(CompetitorShort {
                title,
                channel: it["snippet"]["channelTitle"].as_str().unwrap_or("").to_string(),
                views,
                per_day: per_day(views, published, now),
            });
        }
    }
    Ok(out)
}

/// Fallback: yt-dlp reads each channel's Shorts tab (titles + views only, no login).
fn via_ytdlp(channels: &[String]) -> Result<Vec<CompetitorShort>, String> {
    let exe = std::env::var("YTDLP").unwrap_or_else(|_| "yt-dlp".into());
    let mut out = Vec::new();
    for c in channels.iter().take(6) {
        let url = if c.starts_with('@') { format!("https://www.youtube.com/{}/shorts", c) } else { format!("https://www.youtube.com/channel/{}/shorts", c) };
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--flat-playlist", "--dump-json", "--playlist-end", "15", "--no-warnings", "--sleep-requests", "1", "--socket-timeout", "20", &url]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let o = match output_within(cmd, std::time::Duration::from_secs(90)) {
            Ok(o) => o,
            Err(e) if e.contains("not available") => return Err(e),
            Err(e) => {
                crate::logger::warn(&format!("competitors: {} skipped ({})", c, e));
                continue;
            }
        };
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let v: serde_json::Value = match serde_json::from_str(line) { Ok(v) => v, Err(_) => continue };
            let title = crate::hooks::clean_title(v["title"].as_str().unwrap_or(""));
            let views = v["view_count"].as_u64().unwrap_or(0);
            if title.len() < 8 || views == 0 {
                continue;
            }
            // No dates in flat mode: rank by views (the newest 15 only).
            out.push(CompetitorShort { title, channel: v["channel"].as_str().or(v["uploader"].as_str()).unwrap_or(c).to_string(), views, per_day: views / 30 });
        }
    }
    Ok(out)
}

/// Run a command but give up after `limit` (a stuck yt-dlp must not hang research).
fn output_within(mut cmd: std::process::Command, limit: std::time::Duration) -> Result<std::process::Output, String> {
    use std::process::Stdio;
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("yt-dlp not available: {}", e))?;
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = std::io::Read::read_to_end(o, &mut buf);
        }
        buf
    });
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = reader.join().unwrap_or_default();
                return Ok(std::process::Output { status, stdout, stderr: Vec::new() });
            }
            Ok(None) if start.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("took longer than {} s", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Pure helper (tested): best 12 by views per day, at most 3 per channel.
pub fn rank(mut list: Vec<CompetitorShort>) -> Vec<CompetitorShort> {
    list.sort_by(|a, b| b.per_day.cmp(&a.per_day));
    let mut out: Vec<CompetitorShort> = Vec::new();
    for s in list {
        if out.iter().filter(|x| x.channel == s.channel).count() >= 3 || out.iter().any(|x| x.title == s.title) {
            continue;
        }
        out.push(s);
        if out.len() >= 12 {
            break;
        }
    }
    out
}

/// Competitor top Shorts for a shop, cached 7 days.
pub async fn top(client: &Client, shop_id: &str) -> Vec<CompetitorShort> {
    let path = cache_path(shop_id);
    if let Ok(meta) = std::fs::metadata(&path) {
        let age = meta.modified().ok().and_then(|m| m.elapsed().ok()).map(|e| e.as_secs()).unwrap_or(u64::MAX);
        if let Some(list) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Vec<CompetitorShort>>(&b).ok()) {
            // A full list is good for 7 days; an empty one (nothing found) waits 1 day before the
            // slow yt-dlp fallback (up to ~9 min) is tried again.
            if (!list.is_empty() && age < 7 * 86_400) || (list.is_empty() && age < 86_400) {
                return list;
            }
        }
    }
    let channels = channel_list(shop_id);
    if channels.is_empty() {
        return Vec::new();
    }
    let raw = match via_api(client, shop_id, &channels).await {
        Ok(l) if !l.is_empty() => l,
        Ok(_) | Err(_) => {
            let ch = channels.clone();
            tokio::task::spawn_blocking(move || via_ytdlp(&ch)).await.unwrap_or_else(|e| Err(e.to_string())).unwrap_or_else(|e| {
                crate::logger::warn(&format!("competitors: no data for {} ({})", shop_id, e));
                Vec::new()
            })
        }
    };
    let list = rank(raw);
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(&path, serde_json::to_string(&list).unwrap_or_default());
    if !list.is_empty() {
        crate::logger::info(&format!("competitors: {} top Shorts from {} channels for {}", list.len(), channels.len(), shop_id));
    }
    list
}

/// The part of the script prompt with competitor hooks. Empty when none.
pub fn prompt_block(list: &[CompetitorShort]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = list.iter().map(|s| format!("- \"{}\" (~{} views a day)", s.title.replace('"', "'"), s.per_day)).collect();
    format!(
        "\nCOMPETITOR HOOKS: our competitors' fastest-growing recent Shorts. Learn the pattern of the first \
         words, NEVER copy their words, never name their channels, brands or people:\n{}\n",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_rates_and_ranking() {
        assert_eq!(iso_seconds("PT59S"), 59);
        assert_eq!(iso_seconds("PT1M5S"), 65);
        assert_eq!(iso_seconds("PT1H"), 3600);
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-03T00:00:00Z").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(per_day(1000, "2026-11-23T00:00:00Z", now), 100);
        assert_eq!(per_day(50, "2026-12-03T00:00:00Z", now), 50);
        let s = |t: &str, c: &str, d: u64| CompetitorShort { title: t.into(), channel: c.into(), views: d, per_day: d };
        let r = rank(vec![s("a one", "A", 5), s("a two", "A", 9), s("a three", "A", 8), s("a four", "A", 7), s("b one", "B", 6)]);
        assert_eq!(r.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(), vec!["a two", "a three", "a four", "b one"]);
        assert!(prompt_block(&r).contains("NEVER copy"));
    }
}
