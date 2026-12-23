//! Write the Instagram + TikTok versions of one concept.
#![allow(dead_code)]
use super::pick::{self, PastShort};
use super::{check, prompt, SHORT_PLATFORMS};
use crate::models::{ShortForm, VideoConcept, ALL_SHOPS};

/// Most real page paths we show the writer.
const MAX_PAGES: usize = 40;

/// Real catalog pages the writer may name in `products`: the concept's own page first, then
/// products, then plans and guides, no repeats, at most MAX_PAGES. Pure (tested).
fn page_list(target_path: &str, catalog_paths: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        let p = p.trim();
        if !p.is_empty() && p.starts_with('/') && !out.iter().any(|x| x == p) && out.len() < MAX_PAGES {
            out.push(p.to_string());
        }
    };
    add(target_path);
    for p in catalog_paths.iter().filter(|p| p.starts_with("/products/")) {
        add(p);
    }
    for p in catalog_paths {
        add(p);
    }
    out
}

/// The second-try prompt: the first prompt plus the problems the check found.
fn retry_prompt(prompt: &str, problems: &[String]) -> String {
    let list: Vec<String> = problems.iter().map(|p| format!("- {}", p)).collect();
    format!("{}\n\nYour last answer had these problems, fix all of them:\n{}", prompt, list.join("\n"))
}

/// For each platform in SHORT_PLATFORMS: pick -> prompt -> LLM -> check (one retry with
/// the problems). A platform that fails is logged and left out (falls back to the shared video).
pub async fn make_variants(client: &reqwest::Client, c: &VideoConcept, history: &[PastShort], today: chrono::NaiveDate) -> Vec<ShortForm> {
    let mut out: Vec<ShortForm> = Vec::new();
    if !super::enabled(&c.shop) {
        return out;
    }
    let disabled = std::env::var("DISABLED_PLATFORMS").unwrap_or_default();

    // Real page paths of the shop (sitemap, or the saved copy). Fall back to the concept's page.
    let mut catalog_paths: Vec<String> = Vec::new();
    if let Some(shop) = ALL_SHOPS.iter().find(|s| s.id == c.shop) {
        catalog_paths = crate::catalog::load_targets(client, shop).await.into_iter().map(|t| t.path).collect();
    }
    let pages = page_list(&c.target_path, &catalog_paths);
    let lessons = crate::performance::shortform_lessons(&c.shop);

    for platform in SHORT_PLATFORMS {
        if crate::cloud_post::platform_disabled(&disabled, &c.shop, platform) {
            continue;
        }
        let Some((f, p)) = pick::pick(platform, history, today, &c.id) else {
            crate::logger::warn(&format!("shortform: no format/pattern for {} (concept {})", platform, c.id));
            continue;
        };
        let series_part = if f.id == "series" { pick::next_series_part(platform, history) } else { 0 };
        let bank = crate::hooks::platform_bank(&c.shop, platform);
        let base = prompt::build_prompt(c, platform, f, p, series_part, &bank, &lessons, &pages);

        let mut current = base.clone();
        let mut last_problems = String::new();
        let mut done = false;
        for attempt in 1..=2 {
            let (text, provider) = match crate::research::ask_any(client, &current).await {
                Ok(r) => r,
                Err(e) => {
                    last_problems = format!("no answer from the AI: {}", e);
                    break; // every provider already failed; a second try would only repeat it
                }
            };
            let problems = match prompt::parse(&text, platform, f, p, series_part) {
                Ok(mut sf) => match check::check(&mut sf, c) {
                    Ok(()) => {
                        crate::logger::info(&format!("shortform: {} ok, format {}, pattern {}, provider {}", platform, f.id, p.id, provider));
                        out.push(sf);
                        done = true;
                        break;
                    }
                    Err(problems) => problems,
                },
                Err(e) => vec![format!("the reply could not be read: {}", e)],
            };
            last_problems = problems.join("; ");
            if attempt == 1 {
                current = retry_prompt(&base, &problems);
            }
        }
        if !done {
            crate::logger::warn(&format!("shortform: {} skipped for '{}' (format {}, pattern {}): {}", platform, c.id, f.id, p.id, last_problems));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn page_list_puts_own_page_first_products_next_and_has_no_repeats() {
        let cat = s(&["/guides/a", "/products/x", "/plans/b", "/products/y", "/products/x"]);
        let got = page_list("/products/y", &cat);
        assert_eq!(got, s(&["/products/y", "/products/x", "/guides/a", "/plans/b"]));
    }

    #[test]
    fn page_list_is_capped_and_ignores_junk() {
        let cat: Vec<String> = (0..100).map(|i| format!("/products/p{}", i)).collect();
        assert_eq!(page_list("", &cat).len(), MAX_PAGES);
        assert!(page_list("not-a-path", &[]).is_empty());
        assert_eq!(page_list("/products/z", &[]), s(&["/products/z"]));
    }

    #[test]
    fn retry_prompt_lists_every_problem() {
        let r = retry_prompt("BASE", &s(&["too long", "invented result"]));
        assert!(r.starts_with("BASE\n\nYour last answer had these problems, fix all of them:\n"));
        assert!(r.ends_with("- too long\n- invented result"));
    }

    #[tokio::test]
    async fn other_shops_get_no_variants() {
        let client = reqwest::Client::new();
        let mut c = VideoConcept::new("parent");
        c.id = "x".into();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 18).unwrap();
        assert!(make_variants(&client, &c, &[], today).await.is_empty());
    }
}
