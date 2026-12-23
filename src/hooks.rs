// hooks.rs - "which hooks work right now": the most-viewed recent YouTube Shorts in each
// shop's niche, found with the shop's own YouTube login (free API quota: 2 searches = 200
// of 10,000 units a day). The script writer gets their titles as examples of hook patterns
// that stop the scroll today. It must never copy them. Any failure just means no examples.

use reqwest::Client;

pub struct TopShort {
    pub title: String,
    pub views: u64,
}

/// What to search for each shop (English, the shops' audience).
fn queries(shop_id: &str) -> &'static [&'static str] {
    match shop_id {
        "beauty" => &["korean skincare tips", "skincare mistakes"],
        _ => &["baby gear parents", "parenting hacks toddler"],
    }
}

fn cache_path(shop_id: &str) -> std::path::PathBuf {
    crate::models::project_root().unwrap_or_default().join("data").join("hooks").join(format!("{}.json", shop_id))
}

/// Up to 12 top Shorts from the last 30 days, most viewed first. Cached for 12 hours.
pub async fn top_shorts(client: &Client, shop_id: &str) -> Vec<TopShort> {
    let path = cache_path(shop_id);
    if let Ok(meta) = std::fs::metadata(&path) {
        let fresh = meta.modified().ok().and_then(|m| m.elapsed().ok()).map(|e| e.as_secs() < 12 * 3600).unwrap_or(false);
        // Also search again when the competitor channels were never saved (competitors.rs).
        if fresh && crate::competitors::have_channels(shop_id) {
            if let Ok(v) = std::fs::read(&path).map(|b| serde_json::from_slice::<serde_json::Value>(&b).unwrap_or_default()) {
                // The cache is only written after a successful search, so an empty list is a real
                // "nothing found" and must not trigger a new 200-unit search on every run.
                return from_json(&v);
            }
        }
    }
    match fetch(client, shop_id).await {
        Ok(list) => {
            let v = serde_json::json!(list.iter().map(|t| serde_json::json!({"title": t.title, "views": t.views})).collect::<Vec<_>>());
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(&path, v.to_string());
            crate::logger::info(&format!("hooks: {} top Shorts found for {}", list.len(), shop_id));
            list
        }
        Err(e) => {
            crate::logger::warn(&format!("hooks: no hook research for {} ({})", shop_id, e));
            Vec::new()
        }
    }
}

fn from_json(v: &serde_json::Value) -> Vec<TopShort> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| Some(TopShort { title: x["title"].as_str()?.to_string(), views: x["views"].as_u64()? })).collect())
        .unwrap_or_default()
}

async fn fetch(client: &Client, shop_id: &str) -> Result<Vec<TopShort>, String> {
    let token = crate::oauth::access_token(client, "youtube", shop_id).await?;
    let after = (chrono::Utc::now() - chrono::Duration::days(30)).format("%Y-%m-%dT00:00:00Z").to_string();
    let mut ids: Vec<String> = Vec::new();
    let mut channels: Vec<String> = Vec::new();
    for q in queries(shop_id) {
        let r = client
            .get("https://www.googleapis.com/youtube/v3/search")
            .bearer_auth(&token)
            .query(&[
                ("part", "snippet"), ("type", "video"), ("videoDuration", "short"), ("order", "viewCount"),
                ("maxResults", "15"), ("relevanceLanguage", "en"), ("regionCode", "US"), ("publishedAfter", after.as_str()), ("q", q),
            ])
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let st = r.status().as_u16();
        let v: serde_json::Value = r.json().await.unwrap_or_default();
        if st >= 300 {
            return Err(format!("search HTTP {}: {}", st, v["error"]["message"].as_str().unwrap_or("")));
        }
        for it in v["items"].as_array().cloned().unwrap_or_default() {
            if let Some(c) = it["snippet"]["channelId"].as_str() {
                if !channels.iter().any(|x| x == c) {
                    channels.push(c.to_string());
                }
            }
            if let Some(id) = it["id"]["videoId"].as_str() {
                if !ids.iter().any(|x| x == id) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    // The channels behind the niche's top Shorts become competitors to study (competitors.rs).
    channels.truncate(8);
    crate::competitors::remember_channels(shop_id, &channels);
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let r = client
        .get("https://www.googleapis.com/youtube/v3/videos")
        .bearer_auth(&token)
        .query(&[("part", "snippet,statistics"), ("id", ids.join(",").as_str())])
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !r.status().is_success() {
        // e.g. quota used up: report it instead of caching an empty list as "0 found".
        return Err(format!("YouTube videos.list answered {}", r.status().as_u16()));
    }
    let v: serde_json::Value = r.json().await.unwrap_or_default();
    let mut list: Vec<TopShort> = v["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|it| {
            let raw = it["snippet"]["title"].as_str()?;
            let title = clean_title(raw);
            let views = it["statistics"]["viewCount"].as_str()?.parse::<u64>().ok()?;
            if title.len() < 8 || !mostly_english(raw.split('#').next().unwrap_or("")) { return None; }
            Some(TopShort { title, views })
        })
        .collect();
    list.sort_by(|a, b| b.views.cmp(&a.views));
    list.truncate(12);
    Ok(list)
}

/// Titles without hashtags, emoji or extra spaces.
pub fn clean_title(t: &str) -> String {
    let t = t.split('#').next().unwrap_or("").replace('|', " ");
    let no_tags: Vec<&str> = t.split_whitespace().collect();
    no_tags.join(" ").chars().filter(|c| c.is_ascii() && !c.is_ascii_control()).collect::<String>().trim().to_string()
}

pub fn mostly_english(t: &str) -> bool {
    // Called on the raw title: accented letters (Spanish, etc.) count against it.
    let letters = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let foreign = t.chars().filter(|c| c.is_alphabetic() && !c.is_ascii()).count();
    foreign == 0 && letters * 2 >= t.chars().count()
}

fn short_views(v: u64) -> String {
    if v >= 1_000_000 { format!("{:.1}M", v as f64 / 1e6) } else if v >= 1000 { format!("{}K", v / 1000) } else { v.to_string() }
}

/// The part of the script prompt that shows what works now. Empty when nothing was found.
pub fn prompt_block(list: &[TopShort]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = list.iter().map(|t| format!("- \"{}\" ({} views)", t.title.replace('"', "'"), short_views(t.views))).collect();
    format!(
        "\nHOOK RESEARCH: the most-viewed Shorts in this niche in the last 30 days. Study WHY their first words \
         stop the scroll (who they call out, the tension, the curiosity). Use the same kinds of patterns, \
         NEVER copy their words, never name their brands or people:\n{}\n",
        lines.join("\n")
    )
}

/// One hook from the competitor study in `hook_bank.json` (Instagram Reels and TikToks).
#[derive(Debug, Clone, PartialEq)]
pub struct BankHook {
    pub hook: String,
    pub pattern: String,
    /// "instagram", "tiktok" or "" (not tagged).
    pub platform: String,
}

/// The committed copy, used when the file next to the app is missing (e.g. a copied exe).
const HOOK_BANK_DEFAULT: &str = include_str!("../hook_bank.json");

/// The text of `hook_bank.json`: the project-root file, else the committed default.
fn bank_text() -> String {
    let file = crate::models::project_root().ok().map(|r| r.join("hook_bank.json"));
    file.and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_else(|| HOOK_BANK_DEFAULT.to_string())
}

/// Up to 16 study hooks for one shop. The owner can edit `hook_bank.json` without a rebuild.
pub fn hook_bank(shop_id: &str) -> Vec<BankHook> {
    parse_bank(&bank_text(), shop_id)
}

/// All valid entries of one key (empty hooks skipped), at most `cap` of them.
fn parse_key(v: &serde_json::Value, key: &str, cap: usize) -> Vec<BankHook> {
    v[key]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let hook = x["hook"].as_str()?.trim().to_string();
                    if hook.is_empty() { return None; }
                    Some(BankHook {
                        hook,
                        pattern: x["pattern"].as_str().unwrap_or("").trim().to_string(),
                        platform: x["platform"].as_str().unwrap_or("").trim().to_string(),
                    })
                })
                .take(cap)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_bank(text: &str, shop_id: &str) -> Vec<BankHook> {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    parse_key(&v, shop_id, 16)
}

/// Hook patterns for one platform version (`"instagram"` or `"tiktok"`) of a shop's videos.
/// First the entries of key `"{shop_id}_{platform}"` (the new list, capped at 32), then the entries of
/// key `shop_id` tagged with the same platform (case-insensitive; the old list, appended uncapped).
/// Empty when there are none.
pub fn platform_bank(shop_id: &str, platform: &str) -> Vec<BankHook> {
    parse_platform_bank(&bank_text(), shop_id, platform)
}

fn parse_platform_bank(text: &str, shop_id: &str, platform: &str) -> Vec<BankHook> {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let mut out = parse_key(&v, &format!("{shop_id}_{platform}"), 32);
    out.extend(parse_key(&v, shop_id, usize::MAX).into_iter().filter(|b| b.platform.eq_ignore_ascii_case(platform)));
    out
}

/// The part of the script prompt with the study hooks. Empty when the shop has none.
pub fn bank_prompt_block(bank: &[BankHook]) -> String {
    if bank.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = bank
        .iter()
        .map(|b| if b.pattern.is_empty() { format!("- \"{}\"", b.hook.replace('"', "'")) } else { format!("- {}: \"{}\"", b.pattern, b.hook.replace('"', "'")) })
        .collect();
    format!(
        "\nHOOK BANK: openings from top K-beauty Instagram Reels and TikToks, with their pattern. These are PATTERNS TO LEARN, \
         never to copy: write your own words for our page, never reuse their wording, brands or people, and keep every honesty rule \
         (an authority hook only with a real source on our page):\n{}\n",
        lines.join("\n")
    )
}

/// Like `bank_prompt_block`, for the Instagram Reel / TikTok versions. Empty when the bank is empty.
pub fn platform_bank_prompt_block(bank: &[BankHook]) -> String {
    if bank.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = bank
        .iter()
        .map(|b| if b.pattern.is_empty() { format!("- \"{}\"", b.hook.replace('"', "'")) } else { format!("- {}: \"{}\"", b.pattern, b.hook.replace('"', "'")) })
        .collect();
    format!(
        "\nHOOK PATTERNS for this platform: openings that work on it, each with its pattern name. Learn the SHAPE of the hook from them, \
         never copy them word for word: write your own words for our page and do not reuse their words, brands or people. \
         Keep every honesty rule:\n{}\n",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_cleaned_and_block_is_built() {
        assert_eq!(clean_title("Stop doing THIS to your skin \u{1F631} #skincare #shorts"), "Stop doing THIS to your skin");
        assert_eq!(clean_title("viral product#toner#fyp"), "viral product");
        assert!(!mostly_english("Errores de ser Mam\u{00E1} Primeriza"));
        let b = prompt_block(&[TopShort { title: "You're washing your face wrong".into(), views: 1_250_000 }]);
        assert!(b.contains("1.2M views") || b.contains("1.3M views"));
        assert!(b.contains("NEVER copy"));
        assert_eq!(prompt_block(&[]), "");
    }

    #[test]
    fn hook_bank_is_read_and_framed_as_patterns_not_copy() {
        let bank = parse_bank(HOOK_BANK_DEFAULT, "beauty");
        assert_eq!(bank.len(), 2, "{bank:?}");
        assert!(bank.iter().any(|b| b.pattern == "verdict"));
        // every pattern in the bank is a known hook pattern
        for b in &bank {
            assert_eq!(crate::research::pattern_key(&b.pattern), b.pattern, "unknown pattern {}", b.pattern);
        }
        let block = bank_prompt_block(&bank);
        assert!(block.contains("never to copy") && block.contains("Compare two textures"));
        assert_eq!(bank_prompt_block(&parse_bank(HOOK_BANK_DEFAULT, "parent")), "");
        assert!(parse_bank("not json", "beauty").is_empty());
        assert_eq!(parse_bank(r#"{"beauty":[{"hook":" x "},{"hook":""}]}"#, "beauty"), vec![BankHook { hook: "x".into(), pattern: String::new(), platform: String::new() }]);
    }

    #[test]
    fn platform_keys_parse_and_merge_with_tagged_old_entries() {
        let json = r#"{
            "beauty": [{"pattern":"verdict","hook":"old ig","platform":"Instagram"},{"pattern":"pov","hook":"old tt","platform":"tiktok"},{"hook":"untagged"}],
            "beauty_instagram": [{"pattern":"equation","hook":" new ig ","platform":"instagram"},{"hook":""}],
            "beauty_tiktok": [{"pattern":"series","hook":"new tt","platform":"tiktok"}]
        }"#;
        let ig = parse_platform_bank(json, "beauty", "instagram");
        assert_eq!(ig.iter().map(|b| b.hook.as_str()).collect::<Vec<_>>(), vec!["new ig", "old ig"]);
        assert_eq!(ig[0].platform, "instagram");
        let tt = parse_platform_bank(json, "beauty", "tiktok");
        assert_eq!(tt.iter().map(|b| b.hook.as_str()).collect::<Vec<_>>(), vec!["new tt", "old tt"]);
        assert!(parse_platform_bank(json, "parent", "instagram").is_empty());
        assert!(parse_platform_bank("not json", "beauty", "tiktok").is_empty());
        // the main-script bank ignores the platform keys and keeps the tag
        let main = parse_bank(json, "beauty");
        assert_eq!(main.len(), 3);
        assert_eq!(main[0].platform, "Instagram");
        assert_eq!(main[2].platform, "");
    }

    #[test]
    fn platform_bank_on_the_default_file_has_new_plus_old_tagged() {
        // new list capped at 32, old tagged list appended uncapped
        let ig = parse_platform_bank(HOOK_BANK_DEFAULT, "beauty", "instagram");
        assert_eq!(ig.len(), 2, "{ig:?}");
        assert!(ig.iter().all(|b| b.platform == "instagram"));
        let tt = parse_platform_bank(HOOK_BANK_DEFAULT, "beauty", "tiktok");
        assert_eq!(tt.len(), 2, "{tt:?}");
        assert!(tt.iter().all(|b| b.platform == "tiktok"));
        assert!(parse_platform_bank(HOOK_BANK_DEFAULT, "parent", "tiktok").is_empty());
        // the main script bank is unchanged: the first 16 of the shop key
        let main = parse_bank(HOOK_BANK_DEFAULT, "beauty");
        assert_eq!(main.len(), 2);
        assert_eq!(main[0].hook, "Compare two textures before choosing");
        assert_eq!(main[1].hook, "One detail to check before buying");
        assert_eq!(hook_bank("beauty").len(), 2);
    }

    #[test]
    fn platform_block_is_framed_as_patterns_and_empty_for_none() {
        assert_eq!(platform_bank_prompt_block(&[]), "");
        let block = platform_bank_prompt_block(&parse_platform_bank(HOOK_BANK_DEFAULT, "beauty", "tiktok"));
        assert!(block.contains("HOOK PATTERNS for this platform") && block.contains("never copy them word for word"));
        assert!(block.contains("Look at the texture up close"));
    }
}
