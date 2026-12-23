// =============================================================================
// catalog.rs - the real pages of each shop (products, plans, guides).
//
// The list comes from the shop's own sitemap.xml, so it is always what is live.
// A copy is kept in data/targets_<shop>.json for when the site cannot be reached.
// Research must pick ONE of these pages per video, and the caption links to it
// with tracking tags (UTM) so you can see which posts bring visitors.
// =============================================================================

use crate::models::ShopConfig;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Target {
    /// Path on the shop site, e.g. "/products/example-hydrating-essence"
    pub path: String,
    /// Human words for the AI, e.g. "example hydrating essence"
    pub label: String,
}

/// Pure helper (tested): read the <loc> addresses of a sitemap and keep the
/// pages worth a video (products, plans, guides).
pub fn parse_sitemap(xml: &str) -> Vec<Target> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<loc>") {
        rest = &rest[i + 5..];
        let Some(j) = rest.find("</loc>") else { break };
        let url = rest[..j].trim();
        rest = &rest[j..];
        // strip "https://host"
        let path = match url.find("://") {
            Some(k) => match url[k + 3..].find('/') {
                Some(p) => &url[k + 3 + p..],
                None => continue,
            },
            None => continue,
        };
        let mut parts = path.trim_matches('/').splitn(2, '/');
        let kind = parts.next().unwrap_or("");
        let slug = parts.next().unwrap_or("");
        if !["products", "plans", "guides"].contains(&kind) || slug.is_empty() || slug.contains('/') {
            continue;
        }
        out.push(Target { path: format!("/{}/{}", kind, slug), label: slug.replace('-', " ") });
    }
    out
}

fn cache_path(shop_id: &str) -> std::path::PathBuf {
    crate::models::project_root().unwrap_or_default().join("data").join(format!("targets_{}.json", shop_id))
}

/// All pages of a shop: live sitemap first, then the saved copy.
pub async fn load_targets(client: &reqwest::Client, shop: &ShopConfig) -> Vec<Target> {
    let url = format!("{}/sitemap.xml", shop.website().trim_end_matches('/'));
    let fetched = match client.get(&url).timeout(std::time::Duration::from_secs(20)).send().await {
        Ok(r) if r.status().is_success() => r.text().await.map(|t| parse_sitemap(&t)).unwrap_or_default(),
        _ => Vec::new(),
    };
    let path = cache_path(shop.id);
    if !fetched.is_empty() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(j) = serde_json::to_string_pretty(&fetched) {
            let _ = std::fs::write(&path, j);
        }
        return fetched;
    }
    std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Pure helper (tested): choose up to `n` pages, skipping ones used recently,
/// and starting from a different place each day so every page gets airtime.
/// Example priority paths plus a seasonal gift guide. Replace these generic paths for your own catalog.
const PRIORITY_PATHS: [&str; 8] = [
    "/products/example-exfoliating-pad",
    "/products/example-sheet-mask",
    "/products/example-moisturizer",
    "/products/example-serum",
    "/products/example-lip-mask",
    "/products/example-hydrating-essence",
    "/products/example-sunscreen",
    "/products/example-retinal-serum",
];
pub const BUYER_TEST_PATHS: [&str; 4] = [
    "/guides/example-exfoliant-comparison",
    "/guides/example-finish-guide",
    "/products/example-sheet-mask",
    "/products/example-exfoliating-pad",
];
const GIFT_GUIDE: &str = "/guides/example-seasonal-gift-guide";
/// 26 Dec 2026 as days since 1970: the gift guide stops being a priority then.
const GIFT_GUIDE_UNTIL_DAY: usize = 20_813;

/// 0 = sells best, 1 = everything else.
pub fn priority_rank(path: &str, day_number: usize) -> u8 {
    if path == GIFT_GUIDE && day_number < GIFT_GUIDE_UNTIL_DAY { return 0; }
    if PRIORITY_PATHS.contains(&path) { 0 } else { 1 }
}

pub fn choose(targets: &[Target], recently_used: &[String], n: usize, day_number: usize) -> Vec<Target> {
    if targets.is_empty() {
        return Vec::new();
    }
    let start = day_number.wrapping_mul(7) % targets.len();
    let mut ordered: Vec<&Target> = targets.iter().cycle().skip(start).take(targets.len()).collect();
    // unused pages first; inside each group guides first (they list several
    // products with buy buttons, so a visitor is more likely to click through),
    // then single products, then plans.
    ordered.sort_by_key(|t| {
        // Until Christmas the gift guide ignores "recently used", so it gets one slot every day.
        let gift_season = t.path == GIFT_GUIDE && day_number < GIFT_GUIDE_UNTIL_DAY;
        let used = !gift_season && recently_used.iter().any(|u| u == &t.path);
        let kind = if t.path.starts_with("/guides/") { 0 } else if t.path.starts_with("/products/") { 1 } else { 2 };
        (used as u8, priority_rank(&t.path, day_number), kind)
    });
    ordered.into_iter().take(n).cloned().collect()
}

/// The page address the caption links to, with tracking tags.
pub fn tracked_url(site: &str, target_path: &str, platform_key: &str, content_id: &str) -> String {
    let base = format!("{}{}", site.trim_end_matches('/'), if target_path.is_empty() { "/" } else { target_path });
    let short: String = content_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    format!(
        "{}?utm_source={}&utm_medium=social&utm_campaign=sma&utm_content={}",
        base, platform_key, short
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn best_sellers_and_gift_guide_go_first() {
        let t = |p: &str| super::Target { path: p.into(), label: p.into() };
        let pages = vec![t("/guides/other"), t("/products/example-sheet-mask"), t("/guides/example-seasonal-gift-guide"), t("/products/plain")];
        let got: Vec<String> = super::choose(&pages, &[], 4, 20_800).into_iter().map(|x| x.path).collect();
        assert_eq!(got[0], "/guides/example-seasonal-gift-guide");
        assert_eq!(got[1], "/products/example-sheet-mask");
        // after Christmas the gift guide is an ordinary guide again
        let later: Vec<String> = super::choose(&pages, &[], 4, 20_900).into_iter().map(|x| x.path).collect();
        assert_eq!(later[0], "/products/example-sheet-mask");
        // before Christmas it stays first even when it was used recently
        let used = vec!["/guides/example-seasonal-gift-guide".to_string()];
        let again: Vec<String> = super::choose(&pages, &used, 1, 20_800).into_iter().map(|x| x.path).collect();
        assert_eq!(again, vec!["/guides/example-seasonal-gift-guide".to_string()]);
        // after Christmas a recently used gift guide goes to the back
        let after: Vec<String> = super::choose(&pages, &used, 4, 20_900).into_iter().map(|x| x.path).collect();
        assert_eq!(after[3], "/guides/example-seasonal-gift-guide");
    }

    use super::*;

    const XML: &str = "<urlset><url><loc>https://x.app/</loc></url><url><loc>https://x.app/products/example-hydrating-essence</loc></url>\
        <url><loc>https://x.app/plans/example-routine-14-days</loc></url><url><loc>https://x.app/about</loc></url>\
        <url><loc>https://x.app/plans</loc></url><url><loc>https://x.app/guides/a-b</loc></url></urlset>";

    #[test]
    fn sitemap_keeps_only_content_pages() {
        let t = parse_sitemap(XML);
        let paths: Vec<&str> = t.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths, vec!["/products/example-hydrating-essence", "/plans/example-routine-14-days", "/guides/a-b"]);
        assert_eq!(t[0].label, "example hydrating essence");
    }

    #[test]
    fn choose_skips_used_and_rotates() {
        let t = parse_sitemap(XML);
        let used = vec!["/products/example-hydrating-essence".to_string()];
        let c = choose(&t, &used, 2, 0);
        assert_eq!(c.len(), 2);
        assert!(!c.iter().any(|x| x.path == "/products/example-hydrating-essence"));
        assert!(choose(&[], &used, 3, 0).is_empty());
    }

    #[test]
    fn choose_puts_guides_first() {
        let t = parse_sitemap(XML);
        let c = choose(&t, &[], 3, 0);
        // best-seller pages beat the guide-first rule (10 Dec 2026)
        assert_eq!(c[0].path, "/products/example-hydrating-essence");
        assert_eq!(c[1].path, "/guides/a-b");
    }

    #[test]
    fn tracked_url_has_tags() {
        let u = tracked_url("https://x.app/", "/products/a", "tiktok", "abcd-1234-zz");
        assert_eq!(u, "https://x.app/products/a?utm_source=tiktok&utm_medium=social&utm_campaign=sma&utm_content=abcd1234");
        assert!(tracked_url("https://x.app", "", "youtube", "id").starts_with("https://x.app/?utm_source=youtube"));
    }
}
