//! Bing Webmaster Tools (free key, no card): our own sites' Bing search phrases and
//! sending our page links to Bing so new pages get listed fast.
//! Key: BING_WEBMASTER_API_KEY. Missing key = quietly do nothing.

use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

const API: &str = "https://ssl.bing.com/webmaster/api.svc/json/";

fn key() -> Option<String> {
    std::env::var("BING_WEBMASTER_API_KEY").ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

fn site(shop_id: &str) -> Option<&'static str> {
    crate::models::ALL_SHOPS.iter().find(|s| s.id == shop_id).map(|s| s.website())
}

/// Pure helper (tested): GetQueryStats JSON (one row per query per week) -> phrases people
/// typed on Bing before seeing our site, most seen first, as "phrase (N views, M clicks on Bing)".
pub fn parse_queries(body: &str, limit: usize) -> Vec<String> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let mut sum: HashMap<String, (u64, u64)> = HashMap::new();
    for row in v["d"].as_array().cloned().unwrap_or_default() {
        let q = row["Query"].as_str().unwrap_or("").trim().to_lowercase();
        if q.len() < 3 || q.len() > 70 || !q.is_ascii() {
            continue;
        }
        let e = sum.entry(q).or_insert((0, 0));
        e.0 += row["Impressions"].as_u64().unwrap_or(0);
        e.1 += row["Clicks"].as_u64().unwrap_or(0);
    }
    let mut list: Vec<(String, (u64, u64))> = sum.into_iter().filter(|(_, (i, _))| *i > 0).collect();
    list.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(&b.0)));
    list.into_iter()
        .take(limit)
        .map(|(q, (i, c))| format!("{} ({} views, {} clicks on Bing)", q, i, c))
        .collect()
}

/// Phrases that already bring our own site up on Bing (empty until Bing has data).
pub async fn own_queries(client: &Client, shop_id: &str, limit: usize) -> Vec<String> {
    let (Some(k), Some(s)) = (key(), site(shop_id)) else { return Vec::new() };
    let res = client
        .get(format!("{}GetQueryStats", API))
        .query(&[("siteUrl", s), ("apikey", k.as_str())])
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => parse_queries(&r.text().await.unwrap_or_default(), limit),
        // Say why, so a bad Bing key does not look like "no search data yet".
        Ok(r) => {
            crate::logger::warn(&format!("bing: search phrases for {} answered HTTP {}", shop_id, r.status().as_u16()));
            Vec::new()
        }
        Err(e) => {
            crate::logger::warn(&format!("bing: search phrases for {} failed: {}", shop_id, e.without_url()));
            Vec::new()
        }
    }
}

/// Pure helper (tested): every <loc> link in a sitemap.
pub fn sitemap_links(xml: &str) -> Vec<String> {
    xml.split("<loc>")
        .skip(1)
        .filter_map(|p| p.split("</loc>").next())
        .map(|s| s.trim().replace("&amp;", "&"))
        .filter(|s| s.starts_with("http"))
        .collect()
}

/// Pure helper (tested): links whose <lastmod> is within `days` of `today` (YYYY-MM-DD), plus
/// the home page. If the sitemap has no dates at all, every link.
pub fn recent_links(xml: &str, today: chrono::NaiveDate, days: i64) -> Vec<String> {
    let mut out = Vec::new();
    let mut any_date = false;
    for url in xml.split("<url>").skip(1) {
        let Some(loc) = sitemap_links(&format!("<loc>{}", url.split("<loc>").nth(1).unwrap_or(""))).into_iter().next() else { continue };
        let date = url.split("<lastmod>").nth(1).and_then(|r| r.get(..10)).and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
        any_date |= date.is_some();
        let home = loc.trim_end_matches('/').matches('/').count() <= 2;
        if home || date.map(|d| (today - d).num_days() <= days).unwrap_or(false) {
            out.push(loc);
        }
    }
    if any_date { out } else { sitemap_links(xml) }
}

/// Send the shop's new or changed pages (last 8 days) to Bing (free quota: 100 links a day per site).
pub async fn submit_sitemap(client: &Client, shop_id: &str) -> Result<String, String> {
    let k = key().ok_or("no BING_WEBMASTER_API_KEY")?;
    let s = site(shop_id).ok_or(format!("unknown shop {}", shop_id))?;
    let xml = client
        .get(format!("{}sitemap.xml", s))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("sitemap: {}", e.without_url()))?
        .text()
        .await
        .map_err(|e| format!("sitemap: {}", e.without_url()))?;
    let mut links = recent_links(&xml, chrono::Utc::now().date_naive(), 8);
    if links.is_empty() {
        return Err(format!("{}: sitemap has no links", shop_id));
    }
    let quota: u64 = match client
        .get(format!("{}GetUrlSubmissionQuota", API))
        .query(&[("siteUrl", s), ("apikey", k.as_str())])
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => r.json::<Value>().await.ok().and_then(|v| v["d"]["DailyQuota"].as_u64()).unwrap_or(100),
        Err(_) => 100,
    };
    links.truncate(quota.min(100) as usize);
    if links.is_empty() {
        return Ok(format!("{}: Bing daily quota used up, nothing sent", shop_id));
    }
    let r = client
        .post(format!("{}SubmitUrlBatch?apikey={}", API, k))
        .json(&serde_json::json!({ "siteUrl": s, "urlList": links }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("Bing submit: {}", e.without_url()))?;
    let code = r.status();
    let body = r.text().await.unwrap_or_default();
    if !code.is_success() {
        return Err(format!("Bing submit {}: {}", code, body.chars().take(200).collect::<String>()));
    }
    Ok(format!("{}: sent {} page links to Bing", shop_id, links.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_and_sitemap() {
        let q = parse_queries(
            r#"{"d":[{"Query":"Skin Care","Impressions":5,"Clicks":1},{"Query":"skin care","Impressions":7,"Clicks":0},{"Query":"samplebrand","Impressions":3,"Clicks":2},{"Query":"zero","Impressions":0,"Clicks":0}]}"#,
            5,
        );
        assert_eq!(q, vec!["skin care (12 views, 1 clicks on Bing)".to_string(), "samplebrand (3 views, 2 clicks on Bing)".to_string()]);
        assert!(parse_queries(r#"{"d":[]}"#, 5).is_empty());
        let l = sitemap_links("<urlset><url><loc>https://a.app/</loc></url><url><loc> https://a.app/p?x=1&amp;y=2 </loc></url></urlset>");
        assert_eq!(l, vec!["https://a.app/".to_string(), "https://a.app/p?x=1&y=2".to_string()]);
        let d = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let xml = "<urlset><url><loc>https://a.app/</loc><lastmod>2026-01-01</lastmod></url><url><loc>https://a.app/new</loc><lastmod>2026-12-01</lastmod></url><url><loc>https://a.app/old</loc><lastmod>2026-10-01</lastmod></url></urlset>";
        assert_eq!(recent_links(xml, d, 8), vec!["https://a.app/".to_string(), "https://a.app/new".to_string()]);
        assert_eq!(recent_links("<urlset><url><loc>https://a.app/x</loc></url></urlset>", d, 8), vec!["https://a.app/x".to_string()]);
    }
}
