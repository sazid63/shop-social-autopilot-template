// stock.rs - free stock video clips (Pixabay), one per shot.
//
// - Search answers are cached for 24 h (Pixabay asks for this) in data/stock/search.
// - Downloaded clips are kept in data/stock/clips and reused; old ones are pruned.
// - Clips used in the last 14 days are avoided so videos do not look the same.
// - Every video gets a credits list (provider, author, page) saved next to it.

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const SEARCH_CACHE_HOURS: i64 = 24;
const AVOID_REPEAT_DAYS: i64 = 14;
const KEEP_CLIPS_DAYS: u64 = 30;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StockClip {
    /// "pixabay-456"
    pub id: String,
    pub provider: String,
    pub author: String,
    pub page_url: String,
    pub link: String,
    pub seconds: f64,
    /// Words that describe the clip (Pixabay tags).
    #[serde(default)]
    pub tags: String,
}

fn stock_dir() -> Result<PathBuf, String> {
    let d = crate::models::project_root().map_err(|e| e.to_string())?.join("data").join("stock");
    std::fs::create_dir_all(d.join("search")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(d.join("clips")).map_err(|e| e.to_string())?;
    Ok(d)
}

/// mp4 clips (at least 5 s) from a Pixabay video search answer. Mostly wide; the
/// video filter crops them to portrait.
pub fn pixabay_clips(v: &serde_json::Value) -> Vec<StockClip> {
    let mut out = Vec::new();
    for h in v["hits"].as_array().into_iter().flatten() {
        let secs = h["duration"].as_f64().unwrap_or(0.0);
        if secs < 5.0 {
            continue;
        }
        let pick = ["medium", "large", "small"]
            .iter()
            .find_map(|q| h["videos"][*q]["url"].as_str().filter(|u| !u.is_empty()));
        if let Some(url) = pick {
            out.push(StockClip {
                id: format!("pixabay-{}", h["id"].as_i64().unwrap_or(0)),
                provider: "Pixabay".into(),
                author: h["user"].as_str().unwrap_or("").to_string(),
                page_url: h["pageURL"].as_str().unwrap_or("").to_string(),
                link: url.to_string(),
                seconds: secs,
                tags: h["tags"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    out
}

/// Simple stable file name for a query (no hashing crate needed).
pub fn cache_name(provider: &str, query: &str) -> String {
    let q: String = query
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let q = q.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
    format!("{}-{}.json", provider.to_lowercase(), q.chars().take(80).collect::<String>())
}

#[derive(Serialize, Deserialize)]
struct CachedSearch {
    at: String,
    answer: serde_json::Value,
}

async fn search_raw(client: &Client, provider: &str, query: &str, key: &str) -> Result<serde_json::Value, String> {
    let cache = stock_dir()?.join("search").join(cache_name(provider, query));
    if let Ok(text) = std::fs::read_to_string(&cache) {
        if let Ok(c) = serde_json::from_str::<CachedSearch>(&text) {
            let fresh = chrono::DateTime::parse_from_rfc3339(&c.at)
                .map(|t| chrono::Utc::now().signed_duration_since(t).num_hours() < SEARCH_CACHE_HOURS)
                .unwrap_or(false);
            if fresh {
                return Ok(c.answer);
            }
        }
    }
    // Both sites block quick bursts (HTTP 429): space searches out and wait/retry on 429.
    let mut answer: Option<serde_json::Value> = None;
    for attempt in 0..3u64 {
        tokio::time::sleep(std::time::Duration::from_millis(1200 + 2500 * attempt)).await;
        let req = client.get(format!(
            "https://pixabay.com/api/videos/?key={}&q={}&per_page=30&safesearch=true&video_type=film",
            key,
            urlencoding::encode(query)
        ));
        let resp = req
            .header("User-Agent", "SocialMediaAutomation/1.0")
            .send()
            .await
            .map_err(|e| format!("{} request failed: {}", provider, e.without_url()))?;
        let status = resp.status().as_u16();
        if status == 429 && attempt < 2 {
            continue;
        }
        if !resp.status().is_success() {
            return Err(format!("{} HTTP {}", provider, status));
        }
        answer = Some(resp.json().await.map_err(|e| e.to_string())?);
        break;
    }
    let answer = answer.ok_or_else(|| format!("{} kept saying too many requests", provider))?;
    let saved = CachedSearch { at: chrono::Utc::now().to_rfc3339(), answer: answer.clone() };
    let _ = std::fs::write(&cache, serde_json::to_string(&saved).unwrap_or_default());
    Ok(answer)
}

/// All clips for a query from Pixabay.
async fn search(client: &Client, query: &str) -> (Vec<StockClip>, Vec<String>) {
    let mut clips = Vec::new();
    let mut why = Vec::new();
    for key in crate::research::collect_provider_keys("PIXABAY").into_iter().take(1) {
        match search_raw(client, "pixabay", query, &key).await {
            Ok(v) => clips.extend(pixabay_clips(&v)),
            Err(e) => why.push(e),
        }
    }
    (clips, why)
}

fn used_path() -> Result<PathBuf, String> {
    Ok(stock_dir()?.join("used.json"))
}

fn load_used() -> HashMap<String, String> {
    used_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_used(used: &HashMap<String, String>) {
    if let Ok(p) = used_path() {
        let _ = std::fs::write(p, serde_json::to_string_pretty(used).unwrap_or_default());
    }
}

/// Never use clips tagged with these (animals and other off-topic things).
const BANNED_TAGS: [&str; 32] = [
    "animal", "animals", "bird", "birds", "duck", "duckling", "bee", "bees", "insect", "chameleon", "lizard",
    "reptile", "dog", "cat", "fish", "horse", "wildlife", "zoo", "butterfly", "spider", "snake", "puppy",
    "cartoon", "animation", "animated", "3d", "render", "rendering", "robot", "knight", "chroma", "greenscreen",
];

/// A clip must show something from the shop's world.
fn shop_words(shop: &str) -> &'static [&'static str] {
    if shop == "parent" {
        &["baby", "child", "children", "kid", "kids", "toddler", "family", "mother", "father", "parent", "mom", "dad",
          "home", "house", "kitchen", "stroller", "car", "nursery", "room", "people", "woman", "man", "hand", "playground", "toy"]
    } else {
        &["woman", "women", "girl", "face", "skin", "skincare", "makeup", "beauty", "cosmetic", "cosmetics", "cream",
          "model", "lady", "hand", "hands", "spa", "lips", "eye", "eyes", "hair", "mirror", "bathroom", "serum", "people", "portrait"]
    }
}

fn tag_words(tags: &str) -> Vec<String> {
    tags.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect()
}

/// Same word, allowing simple endings: "apply" ~ "applying", "gate" ~ "gates".
fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let n = ac.len().min(bc.len());
    n >= 4 && ac[..n.min(5)] == bc[..n.min(5)]
}

/// How well a clip fits: None = not allowed; Some(n) = n search words found in its tags.
pub fn relevance(clip: &StockClip, query: &str, shop: &str) -> Option<usize> {
    let tags = tag_words(&clip.tags);
    if tags.iter().any(|t| BANNED_TAGS.contains(&t.as_str())) {
        return None;
    }
    if !tags.iter().any(|t| shop_words(shop).iter().any(|w| same_word(t, w))) {
        return None;
    }
    let stop = ["of", "a", "an", "the", "on", "in", "with", "and", "up", "close", "closeup"];
    Some(
        tag_words(query)
            .iter()
            .filter(|q| !stop.contains(&q.as_str()))
            .filter(|q| tags.iter().any(|t| same_word(t, q)))
            .count(),
    )
}

/// Pick a clip: allowed for the shop, best matching the search, not already in this
/// video, preferably not used lately, then a little random among the best few.
pub fn choose<'a>(
    clips: &'a [StockClip],
    query: &str,
    shop: &str,
    in_video: &[String],
    used: &HashMap<String, String>,
    today: chrono::NaiveDate,
    roll: usize,
) -> Option<&'a StockClip> {
    choose_min(clips, query, shop, in_video, used, today, roll, 0)
}

/// Like `choose`, but only clips with at least `min_score` search words in their tags.
#[allow(clippy::too_many_arguments)]
pub fn choose_min<'a>(
    clips: &'a [StockClip],
    query: &str,
    shop: &str,
    in_video: &[String],
    used: &HashMap<String, String>,
    today: chrono::NaiveDate,
    roll: usize,
    min_score: usize,
) -> Option<&'a StockClip> {
    let recent = |id: &str| {
        used.get(id)
            .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .map(|d| (today - d).num_days() < AVOID_REPEAT_DAYS)
            .unwrap_or(false)
    };
    let scored: Vec<(&StockClip, usize)> = clips
        .iter()
        .filter(|c| !in_video.contains(&c.id))
        .filter_map(|c| relevance(c, query, shop).map(|s| (c, s)))
        .filter(|(_, s)| *s >= min_score)
        .collect();
    let fresh: Vec<(&StockClip, usize)> = scored.iter().filter(|(c, _)| !recent(&c.id)).cloned().collect();
    let mut pool = if fresh.is_empty() { scored } else { fresh };
    if pool.is_empty() {
        return None;
    }
    // Best match first; the search's own ranking breaks ties (stable sort).
    pool.sort_by(|a, b| b.1.cmp(&a.1));
    let best = pool[0].1;
    let top: Vec<&StockClip> = pool.iter().take_while(|(_, s)| *s == best).take(3).map(|(c, _)| *c).collect();
    Some(top[roll % top.len()])
}

/// Shorter searches to try when a query finds nothing: "woman applying night cream"
/// -> "night cream" -> the shop's general query.
pub fn fallbacks(query: &str, shop: &str) -> Vec<String> {
    let mut v = vec![query.trim().to_string()];
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.len() > 2 {
        v.push(words[words.len() - 2..].join(" "));
    }
    v.push(if shop == "parent" { "parent baby home".into() } else { "skincare woman face".into() });
    v.retain(|q| !q.is_empty());
    v.dedup();
    v
}

pub async fn fetch_clip_file(client: &Client, clip: &StockClip) -> Result<PathBuf, String> {
    let path = stock_dir()?.join("clips").join(format!("{}.mp4", clip.id));
    if std::fs::metadata(&path).map(|m| m.len() > 50_000).unwrap_or(false) {
        return Ok(path);
    }
    let resp = client.get(&clip.link).send().await.map_err(|e| format!("download failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("download HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() < 50_000 || bytes.len() > 80_000_000 {
        return Err(format!("clip size {} bytes is out of range", bytes.len()));
    }
    std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

/// One clip per query, copied into `work` as clip0.mp4, clip1.mp4 ... in order.
/// A shot that finds nothing reuses an earlier clip. Errors only if no clip at all was found.
pub async fn clips_for_shots(
    client: &Client,
    queries: &[String],
    shop: &str,
    work: &Path,
) -> Result<(Vec<String>, Vec<StockClip>), String> {
    let mut used = load_used();
    let today = chrono::Utc::now().date_naive();
    let mut picked: Vec<StockClip> = Vec::new();
    let mut files: Vec<Option<PathBuf>> = Vec::new();
    let mut why: Vec<String> = Vec::new();
    for q in queries {
        let mut got: Option<(StockClip, PathBuf)> = None;
        let errs_before = why.len();
        'tries: for attempt in fallbacks(q, shop) {
            let (clips, errs) = search(client, &attempt).await;
            why.extend(errs);
            let mut tried: Vec<String> = picked.iter().map(|c| c.id.clone()).collect();
            for _ in 0..3 {
                // At least one search word must be in the clip's tags: a clip that only
                // matches the shop (e.g. any "baby" clip) looked random next to the voice.
                let Some(c) = choose_min(&clips, &attempt, shop, &tried, &used, today, fastrand::usize(0..100), 1) else { break };
                match fetch_clip_file(client, c).await {
                    Ok(p) => {
                        got = Some((c.clone(), p));
                        break 'tries;
                    }
                    Err(e) => {
                        why.push(e);
                        tried.push(c.id.clone());
                    }
                }
            }
        }
        match &got {
            Some((c, _)) => crate::logger::info(&format!("stock: '{}' -> {} ({})", q, c.id, c.provider)),
            None => crate::logger::warn(&format!("stock: nothing usable for '{}' ({})", q, why[errs_before..].join("; "))),
        }
        match got {
            Some((c, p)) => {
                used.insert(c.id.clone(), today.format("%Y-%m-%d").to_string());
                picked.push(c);
                files.push(Some(p));
            }
            None => files.push(None),
        }
    }
    let have: Vec<PathBuf> = files.iter().flatten().cloned().collect();
    if have.is_empty() {
        let mut w = why;
        w.dedup();
        return Err(if w.is_empty() { "no PIXABAY_API_KEY set".into() } else { w.join("; ") });
    }
    save_used(&used);
    let mut names = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let src = f.clone().unwrap_or_else(|| have[i % have.len()].clone());
        let name = format!("clip{}.mp4", i);
        std::fs::copy(&src, work.join(&name)).map_err(|e| e.to_string())?;
        names.push(name);
    }
    Ok((names, picked))
}

/// Only clips that clearly match: the exact search (no shorter fallbacks) and at least
/// `min_score` search words in the clip's tags. One entry per query; None = no strong match
/// (the caller then makes an AI picture for that shot).
pub async fn strong_clips(
    client: &Client,
    queries: &[String],
    shop: &str,
    min_score: usize,
) -> Vec<Option<(StockClip, PathBuf)>> {
    let mut used = load_used();
    let today = chrono::Utc::now().date_naive();
    let mut taken: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for q in queries {
        let (clips, _) = search(client, q).await;
        let mut got = None;
        for _ in 0..2 {
            let Some(c) = choose_min(&clips, q, shop, &taken, &used, today, fastrand::usize(0..100), min_score) else { break };
            taken.push(c.id.clone());
            if let Ok(p) = fetch_clip_file(client, c).await {
                got = Some((c.clone(), p));
                break;
            }
        }
        if let Some((c, _)) = &got {
            used.insert(c.id.clone(), today.format("%Y-%m-%d").to_string());
            crate::logger::info(&format!("stock: strong match for '{}' -> {}", q, c.id));
        }
        out.push(got);
    }
    save_used(&used);
    out
}

/// Write the credits for a video next to it (video.mp4 -> video.credits.json).
pub fn save_credits(video: &Path, clips: &[StockClip]) {
    let path = video.with_extension("credits.json");
    let list: Vec<serde_json::Value> = clips
        .iter()
        .map(|c| serde_json::json!({ "provider": c.provider, "author": c.author, "page": c.page_url, "id": c.id }))
        .collect();
    let _ = std::fs::write(path, serde_json::to_string_pretty(&list).unwrap_or_default());
}

/// Delete cached clips not touched for KEEP_CLIPS_DAYS (best effort).
pub fn prune_clip_cache() {
    let Ok(dir) = stock_dir() else { return };
    let limit = std::time::Duration::from_secs(KEEP_CLIPS_DAYS * 86_400);
    for sub in ["clips", "search"] {
        for e in std::fs::read_dir(dir.join(sub)).into_iter().flatten().flatten() {
            let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|a| a > limit).unwrap_or(false);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: &str) -> StockClip {
        StockClip { id: id.into(), provider: "Pixabay".into(), author: "a".into(), page_url: "p".into(), link: "l".into(), seconds: 10.0, tags: "woman, face, cream".into() }
    }

    fn tagged(id: &str, tags: &str) -> StockClip {
        StockClip { tags: tags.into(), ..clip(id) }
    }

    #[test]
    fn off_topic_clips_are_never_picked() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let used = HashMap::new();
        let clips = vec![
            tagged("lizard", "chameleon, skin, texture, reptile"),
            tagged("book", "book, pages, paper"),
            tagged("good", "woman, skin, face, cream"),
            tagged("ok", "woman, portrait"),
        ];
        assert_eq!(choose(&clips, "close-up of skin texture", "beauty", &[], &used, today, 7).unwrap().id, "good");
        assert_eq!(relevance(&clips[0], "skin texture", "beauty"), None);
        assert_eq!(relevance(&clips[1], "skin texture", "beauty"), None);
        // Parent: a duckling is out even if "baby" is in its tags.
        assert_eq!(relevance(&tagged("d", "duckling, baby, bird"), "baby", "parent"), None);
        assert_eq!(relevance(&tagged("g", "baby, gates, home"), "baby gate", "parent"), Some(2));
        assert_eq!(relevance(&tagged("c", "café, woman, crème"), "crème café", "beauty"), Some(2));
        assert_eq!(relevance(&tagged("k", "knight, shopping, cart, 3d, man"), "cart", "parent"), None);
    }

    #[test]
    fn parses_pixabay_with_credits() {
        let pb = serde_json::json!({"hits":[
            {"id": 9, "duration": 20, "user": "Bo", "pageURL": "https://pixabay.com/v/9", "videos": {"medium": {"url": "https://y/9.mp4"}}},
            {"id": 10, "duration": 2, "videos": {"medium": {"url": "https://y/10.mp4"}}}
        ]});
        let c = pixabay_clips(&pb);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].id.as_str(), c[0].author.as_str(), c[0].page_url.as_str()), ("pixabay-9", "Bo", "https://pixabay.com/v/9"));
    }

    #[test]
    fn avoids_repeats_in_a_video_and_recent_days() {
        let clips = vec![clip("a"), clip("b"), clip("c")];
        let q = "woman face";
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let mut used = HashMap::new();
        used.insert("a".to_string(), "2026-11-20".to_string()); // 5 days ago: avoid
        used.insert("b".to_string(), "2026-10-01".to_string()); // long ago: fine
        let got = choose(&clips, q, "beauty", &["c".to_string()], &used, today, 0).unwrap();
        assert_eq!(got.id, "b");
        // Everything recent or in the video: still returns something not in the video.
        let got = choose(&clips, q, "beauty", &["b".to_string(), "c".to_string()], &used, today, 3).unwrap();
        assert_eq!(got.id, "a");
        assert!(choose(&clips, q, "beauty", &["a".into(), "b".into(), "c".into()], &used, today, 0).is_none());
        // Strong-match mode: "woman face" is in every clip's tags (score 2) but 3 words are needed.
        assert!(choose_min(&clips, q, "beauty", &[], &used, today, 0, 2).is_some());
        assert!(choose_min(&clips, q, "beauty", &[], &used, today, 0, 3).is_none());
    }

    #[test]
    fn shorter_searches_when_nothing_is_found() {
        assert_eq!(fallbacks("woman applying night cream", "beauty"), vec!["woman applying night cream", "night cream", "skincare woman face"]);
        assert_eq!(fallbacks("baby gate", "parent"), vec!["baby gate", "parent baby home"]);
    }

    #[test]
    fn cache_names_are_safe() {
        assert_eq!(cache_name("Pixabay", "Woman's  face / cream!"), "pixabay-woman-s-face-cream.json");
    }
}
