//! Google Search Console (free): the phrases people typed on Google before seeing our sites,
//! and re-sending each site's sitemap so Google re-reads new pages.
//! Login once on the laptop: `--cli login gsc all` (owner's Google account, Chrome no. 1).
//! GitHub uses GSC_OAUTH_CLIENT_ID / GSC_OAUTH_CLIENT_SECRET / GSC_REFRESH_TOKEN_ALL.
//! Not logged in = quietly do nothing (research still runs on Bing + autocomplete).

use reqwest::Client;
use serde_json::Value;
use std::time::Duration;

const API: &str = "https://www.googleapis.com/webmasters/v3/sites/";

fn site(shop_id: &str) -> Option<&'static str> {
    crate::models::ALL_SHOPS.iter().find(|s| s.id == shop_id).map(|s| s.website())
}

/// Ok(None) = never logged in (quietly skipped); Err = a login that exists but broke
/// (revoked / expired refresh token) and must be reported.
async fn token(client: &Client) -> Result<Option<String>, String> {
    match crate::oauth::access_token(client, "gsc", "all").await {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.contains("is not connected") => Ok(None),
        Err(e) => Err(format!("Google Search Console login broken: {} (run: --cli login gsc all)", e)),
    }
}

/// Pure helper (tested): searchAnalytics answer -> "phrase (N views, M clicks, Google rank ~P)",
/// most seen first.
pub fn parse_rows(v: &Value, limit: usize) -> Vec<String> {
    let mut rows: Vec<(String, u64, u64, f64)> = v["rows"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| {
            let q = r["keys"][0].as_str()?.trim().to_lowercase();
            let imp = r["impressions"].as_f64().unwrap_or(0.0) as u64;
            if q.len() < 3 || q.len() > 70 || !q.is_ascii() || imp == 0 {
                return None;
            }
            Some((q, imp, r["clicks"].as_f64().unwrap_or(0.0) as u64, r["position"].as_f64().unwrap_or(0.0)))
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    rows.into_iter()
        .take(limit)
        .map(|(q, i, c, p)| format!("{} ({} views, {} clicks, Google rank ~{:.0})", q, i, c, p.max(1.0)))
        .collect()
}

/// Phrases that already show our site on Google, last 28 days (Google data lags ~3 days).
pub async fn own_queries(client: &Client, shop_id: &str, limit: usize) -> Vec<String> {
    let Some(s) = site(shop_id) else { return Vec::new() };
    let t = match token(client).await {
        Ok(Some(t)) => t,
        Ok(None) => return Vec::new(),
        Err(e) => {
            crate::logger::warn(&e);
            return Vec::new();
        }
    };
    let today = chrono::Utc::now().date_naive();
    let body = serde_json::json!({
        "startDate": (today - chrono::Duration::days(31)).to_string(),
        "endDate": (today - chrono::Duration::days(3)).to_string(),
        "dimensions": ["query"],
        "rowLimit": 50
    });
    let url = format!("{}{}/searchAnalytics/query", API, urlencoding::encode(s));
    match client.post(url).bearer_auth(t).json(&body).timeout(Duration::from_secs(15)).send().await {
        Ok(r) if r.status().is_success() => parse_rows(&r.json::<Value>().await.unwrap_or(Value::Null), limit),
        Ok(r) => {
            crate::logger::warn(&format!("google search: {} answered HTTP {}", shop_id, r.status().as_u16()));
            Vec::new()
        }
        Err(_) => Vec::new(),
    }
}

/// Search report for the owner (CLI `gsc-report beauty 90`): query | page | views | clicks | rank.
pub async fn query_page_report(client: &Client, shop_id: &str, days: i64) -> Result<Vec<String>, String> {
    let s = site(shop_id).ok_or("unknown shop")?;
    let t = token(client).await?.ok_or("Search Console not logged in (run: --cli login gsc all)")?;
    let today = chrono::Utc::now().date_naive();
    let body = serde_json::json!({
        "startDate": (today - chrono::Duration::days(days)).to_string(),
        "endDate": today.to_string(),
        "dimensions": ["query", "page"],
        "rowLimit": 500
    });
    let url = format!("{}{}/searchAnalytics/query", API, urlencoding::encode(s));
    let r = client.post(url).bearer_auth(t).json(&body).timeout(Duration::from_secs(30)).send().await.map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status().as_u16()));
    }
    let v: Value = r.json().await.map_err(|e| e.to_string())?;
    let mut rows: Vec<(String, String, f64, f64, f64)> = v["rows"].as_array().cloned().unwrap_or_default().iter().map(|r| (
        r["keys"][0].as_str().unwrap_or("").to_string(),
        r["keys"][1].as_str().unwrap_or("").replace(s.trim_end_matches('/'), ""),
        r["impressions"].as_f64().unwrap_or(0.0),
        r["clicks"].as_f64().unwrap_or(0.0),
        r["position"].as_f64().unwrap_or(0.0),
    )).collect();
    rows.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    Ok(rows.into_iter().map(|(q, p, i, c, pos)| format!("{} | {} | {} | {} | {:.1}", q, p, i, c, pos)).collect())
}

/// Ask Google to re-read the shop's sitemap (Google has no free "submit this page" API for
/// shop pages; re-sending the sitemap is the official way).
pub async fn submit_sitemap(client: &Client, shop_id: &str) -> Result<String, String> {
    let s = site(shop_id).ok_or(format!("unknown shop {}", shop_id))?;
    let t = token(client).await?.ok_or("Google Search Console not logged in (run: --cli login gsc all)")?;
    let map = format!("{}sitemap.xml", s);
    let url = format!("{}{}/sitemaps/{}", API, urlencoding::encode(s), urlencoding::encode(&map));
    let r = client
        .put(url)
        .bearer_auth(t)
        .header("Content-Length", "0")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("Google: {}", e.without_url()))?;
    if !r.status().is_success() {
        return Err(format!("Google sitemap HTTP {}", r.status().as_u16()));
    }
    Ok(format!("{}: Google re-reads the sitemap", shop_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_ranked() {
        let v: Value = serde_json::from_str(
            r#"{"rows":[{"keys":["example hydrating essence"],"clicks":1,"impressions":4,"position":12.4},{"keys":["Skin Care"],"clicks":0,"impressions":9,"position":7.6},{"keys":["x"],"clicks":0,"impressions":5,"position":1}]}"#,
        )
        .unwrap();
        assert_eq!(
            parse_rows(&v, 5),
            vec!["skin care (9 views, 0 clicks, Google rank ~8)".to_string(), "example hydrating essence (4 views, 1 clicks, Google rank ~12)".to_string()]
        );
        assert!(parse_rows(&Value::Null, 5).is_empty());
    }
}
