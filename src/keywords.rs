// keywords.rs - "what people type right now": Google and YouTube autocomplete suggestions
// for each shop's products. Free, no key (the public suggest endpoint browsers use).
// The script writer gets them so titles, hooks and hashtags use real search words.
// Polite: at most ~16 calls a run, 400 ms apart, 4 s timeout, cached 24 h. Any failure
// just means no suggestions; research runs as before.

use reqwest::Client;
use std::time::Duration;

/// One cache file per shop AND per set of products, so a later research run that picks other
/// products never gets search phrases made for the earlier ones.
fn cache_path(shop_id: &str, seeds: &[String]) -> std::path::PathBuf {
    let dir = crate::models::project_root().unwrap_or_default().join("data").join("keywords");
    // Remove this shop's old cache files (older than 2 days).
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).map(|a| a.as_secs() > 2 * 86_400).unwrap_or(false);
            if old && e.file_name().to_string_lossy().starts_with(shop_id) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    dir.join(format!("{}-{}.json", shop_id, seed_key(seeds)))
}

/// Pure helper (tested): short stable key for a list of seed phrases (FNV-1a, order kept).
pub fn seed_key(seeds: &[String]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in seeds.join("|").bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", h as u32)
}

/// Seed words every run uses, plus up to 6 product/page labels from the catalog.
fn base_seeds(shop_id: &str) -> &'static [&'static str] {
    match shop_id {
        "beauty" => &["korean skincare", "skin care"],
        _ => &["baby gear", "toddler must haves"],
    }
}

/// Pure helper (tested): read the suggest endpoint's JSON ["q", ["s1", "s2", ...]].
pub fn parse_suggest(body: &str) -> Vec<String> {
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    v.get(1)
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|s| s.as_str()).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

/// Pure helper (tested): split "phrase (note)" into the bare phrase and its note (if any).
pub fn split_note(entry: &str) -> (&str, Option<&str>) {
    match entry.rfind(" (") {
        Some(i) if entry.ends_with(')') => (&entry[..i], Some(&entry[i + 2..entry.len() - 1])),
        _ => (entry, None),
    }
}

/// Keep suggestions that are English, not too short, and new.
pub fn merge(into: &mut Vec<String>, more: Vec<String>, seed: &str) {
    for s in more {
        if s == seed.to_lowercase() || s.len() < 6 || s.len() > 70 || !s.is_ascii() || into.iter().any(|x| split_note(x).0 == s) {
            continue;
        }
        into.push(s);
    }
}

async fn suggest(client: &Client, q: &str, youtube: bool) -> Result<Vec<String>, String> {
    let mut params = vec![("client", "firefox"), ("hl", "en"), ("gl", "us"), ("q", q)];
    if youtube {
        params.push(("ds", "yt"));
    }
    let r = client
        .get("https://suggestqueries.google.com/complete/search")
        .query(&params)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    let bytes = r.bytes().await.map_err(|e| e.to_string())?;
    Ok(parse_suggest(&String::from_utf8_lossy(&bytes)))
}

/// Pure helper (tested): Bing Webmaster GetRelatedKeywords JSON -> (phrase, monthly impressions).
pub fn parse_bing(body: &str) -> Vec<(String, u64)> {
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    v.get("d")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let q = x.get("Query")?.as_str()?.trim().to_lowercase();
                    let n = x.get("Impressions")?.as_u64()?;
                    if q.is_empty() { None } else { Some((q, n)) }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Free real search volumes (Bing, last 30 days) for phrases related to `seed`. Needs
/// BING_WEBMASTER_API_KEY (free, no card); without it this returns nothing.
async fn bing_related(client: &Client, seed: &str) -> Result<Vec<(String, u64)>, String> {
    let key = std::env::var("BING_WEBMASTER_API_KEY").map_err(|_| "no key".to_string())?;
    let end = chrono::Utc::now().date_naive();
    let start = end - chrono::Duration::days(30);
    let r = client
        .get("https://ssl.bing.com/webmaster/api.svc/json/GetRelatedKeywords")
        .query(&[("q", seed), ("country", "us"), ("language", "en-US"), ("startDate", &start.to_string()), ("endDate", &end.to_string()), ("apikey", key.trim())])
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    let bytes = r.bytes().await.map_err(|e| e.to_string())?;
    Ok(parse_bing(&String::from_utf8_lossy(&bytes)))
}

/// Pure helper (tested): keep a related phrase only if it contains every word of the seed
/// (spaces ignored, so "korean skin care" matches "korean skincare"; "glass door" does not match
/// "skin care").
pub fn relevant(seed: &str, phrase: &str) -> bool {
    let joined: String = phrase.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    seed.to_lowercase()
        .split_whitespace()
        .filter(|w| w.len() >= 3)
        .all(|w| joined.contains(if w.len() > 3 { w.strip_suffix('s').unwrap_or(w) } else { w }))
}

/// Pure helper (tested), 3 Dec 2026: make sure the real search phrases reach the post.
/// Real phrases that share at least 2 meaningful words with the video (title, hook,
/// description, page) go first, then the AI's own keywords; no repeats, at most 8.
pub fn attach(keywords: &mut Vec<String>, video_text: &str, searches: &[String]) {
    fn words(s: &str) -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 4)
            .map(|w| w.strip_suffix('s').unwrap_or(w).to_string())
            .collect()
    }
    let have = words(video_text);
    let mut scored: Vec<(usize, String)> = searches
        .iter()
        .map(|s| split_note(s).0.trim().to_string())
        .filter(|q| !q.is_empty())
        .map(|q| (words(&q).iter().filter(|w| have.contains(w)).count(), q))
        .filter(|(n, _)| *n >= 2)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out: Vec<String> = Vec::new();
    for k in scored.into_iter().map(|(_, q)| q).take(3).chain(keywords.drain(..)) {
        let k = k.trim().to_string();
        if !k.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&k)) && out.len() < 8 {
            out.push(k);
        }
    }
    *keywords = out;
}

/// Pure helper (tested): Bing phrases with the most searches first, as "phrase (~N searches/month)".
pub fn rank_bing(mut found: Vec<(String, u64)>, limit: usize) -> Vec<String> {
    found.retain(|(q, n)| *n >= 10 && q.len() >= 4 && q.len() <= 70 && q.is_ascii());
    found.sort_by(|a, b| b.1.cmp(&a.1));
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (q, n) in found {
        if seen.contains(&q) {
            continue;
        }
        seen.push(q.clone());
        out.push(format!("{} (~{} searches/month)", q, n));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Up to 36 search phrases for the shop: Bing ones with real volumes first, then YouTube and
/// Google autocomplete. Cached 24 h.
pub async fn suggestions(client: &Client, shop_id: &str, labels: &[String]) -> Vec<String> {
    let mut seeds: Vec<String> = base_seeds(shop_id).iter().map(|s| s.to_string()).collect();
    for l in labels.iter().take(6) {
        let short: String = l.split_whitespace().take(4).collect::<Vec<_>>().join(" ").to_lowercase();
        if short.len() >= 4 && !seeds.contains(&short) {
            seeds.push(short);
        }
    }
    let path = cache_path(shop_id, &seeds);
    if let Ok(meta) = std::fs::metadata(&path) {
        let fresh = meta.modified().ok().and_then(|m| m.elapsed().ok()).map(|e| e.as_secs() < 24 * 3600).unwrap_or(false);
        if fresh {
            if let Ok(list) = std::fs::read(&path).map(|b| serde_json::from_slice::<Vec<String>>(&b).unwrap_or_default()) {
                if !list.is_empty() {
                    return list;
                }
            }
        }
    }
    // Bing first: real search counts (free key). Then autocomplete for long-tail phrases.
    let mut bing: Vec<(String, u64)> = Vec::new();
    for seed in seeds.iter().take(5) {
        match bing_related(client, seed).await {
            Ok(list) => bing.extend(list.into_iter().filter(|(q, _)| relevant(seed, q))),
            Err(_) => break,
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let mut out: Vec<String> = rank_bing(bing, 12);
    // Phrases that already show OUR site on Bing (empty until Bing has data for the site).
    // Phrases that already show OUR site on Bing / Google (empty until there is data or, for
    // Google, until `--cli login gsc all` is done). Skip ones already in the list.
    let mut own = crate::bing::own_queries(client, shop_id, 6).await;
    own.extend(crate::google_search::own_queries(client, shop_id, 8).await);
    for e in own {
        if !out.iter().any(|x| split_note(x).0 == split_note(&e).0) {
            out.push(e);
        }
    }
    let mut errors = 0;
    for seed in &seeds {
        for yt in [true, false] {
            match suggest(client, seed, yt).await {
                Ok(list) => merge(&mut out, list.into_iter().take(5).collect(), seed),
                Err(_) => errors += 1,
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            if errors >= 3 {
                break;
            }
        }
        if errors >= 3 || out.len() >= 30 {
            break;
        }
    }
    out.truncate(36);
    if out.is_empty() {
        crate::logger::warn(&format!("keywords: no search suggestions for {}", shop_id));
        return out;
    }
    // A weak result after errors (rate limit, network) is used now but not cached,
    // so the next run tries again instead of living with it for a day.
    if errors >= 3 && out.len() < 8 {
        crate::logger::warn(&format!("keywords: only {} suggestions for {} after errors, not cached", out.len(), shop_id));
        return out;
    }
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let _ = std::fs::write(&path, serde_json::to_string(&out).unwrap_or_default());
    crate::logger::info(&format!("keywords: {} search suggestions for {}", out.len(), shop_id));
    out
}

/// The part of the script prompt with real search phrases. Empty when none.
pub fn prompt_block(list: &[String]) -> String {
    if list.is_empty() {
        return String::new();
    }
    format!(
        "\nWHAT PEOPLE SEARCH RIGHT NOW (Bing search counts, our own Bing/Google search phrases, Google/YouTube autocomplete): {}.\n\
         The words inside the quotes are the search phrase; the square brackets after it are only a hint about \
         demand and must NEVER appear in the title, script or hashtags. Where one fits the video \
         naturally, use its exact quoted words in the title, the first spoken line or the hashtags. \
         Never force one in.\n",
        list.iter()
            .map(|s| match split_note(s) {
                (q, Some(n)) => format!("\"{}\" [{}]", q, n),
                (q, None) => format!("\"{}\"", q),
            })
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_search_phrases_go_first_when_they_fit_the_video() {
        let mut k = vec!["bottle washer".to_string(), "Baby Bottle Washer".to_string()];
        let searches = vec![
            "baby bottle washer and dryer (~900 searches/month)".to_string(),
            "skin care routine".to_string(),
            "momcozy bottle washer review".to_string(),
        ];
        attach(&mut k, "Momcozy KleanPal Pro: is this baby bottle washer worth it?", &searches);
        assert_eq!(k[0], "baby bottle washer and dryer");
        assert!(k.contains(&"momcozy bottle washer review".to_string()));
        assert!(!k.iter().any(|x| x.contains("skin care")));
        assert_eq!(k.iter().filter(|x| x.eq_ignore_ascii_case("baby bottle washer")).count(), 1);
    }

    #[test]
    fn seed_key_follows_products() {
        let a = vec!["skin care".to_string(), "snail mucin".to_string()];
        let b = vec!["skin care".to_string(), "azelaic acid".to_string()];
        assert_eq!(seed_key(&a), seed_key(&a));
        assert_ne!(seed_key(&a), seed_key(&b));
    }

    #[test]
    fn reads_suggestions_and_filters_them() {
        let body = r#"["baby stroller",["baby stroller","Baby stroller for travel","baby stroller lightweight","x","bebé carriola"]]"#;
        let s = parse_suggest(body);
        assert_eq!(s.len(), 5);
        let mut out = Vec::new();
        merge(&mut out, s, "baby stroller");
        assert_eq!(out, vec!["baby stroller for travel".to_string(), "baby stroller lightweight".to_string()]);
        assert!(parse_suggest("not json").is_empty());
        assert!(prompt_block(&out).contains("\"baby stroller for travel\""));
        assert!(prompt_block(&[]).is_empty());
        assert!(relevant("korean skincare", "korean skin care routine"));
        assert!(!relevant("skin care", "glass door"));
        assert!(relevant("baby gear", "best baby gear 2026"));
        assert!(!relevant("baby gear", "baby shark"));
        assert_eq!(split_note("stroller (~958 searches/month)"), ("stroller", Some("~958 searches/month")));
        assert_eq!(split_note("baby gear"), ("baby gear", None));
        assert!(prompt_block(&["stroller (~958 searches/month)".to_string()]).contains("\"stroller\" [~958 searches/month]"));
        let mut m = vec!["stroller (~958 searches/month)".to_string()];
        merge(&mut m, vec!["stroller".to_string(), "stroller wagon".to_string()], "x");
        assert_eq!(m.len(), 2);
        assert!(!relevant("skin care", "gla cream skin"));
        let b = parse_bing(r#"{"d":[{"Query":"Stroller","Impressions":958},{"Query":"pram","Impressions":3},{"Query":"strollers","Impressions":292}]}"#);
        assert_eq!(b.len(), 3);
        assert_eq!(rank_bing(b, 5), vec!["stroller (~958 searches/month)".to_string(), "strollers (~292 searches/month)".to_string()]);
    }
}
