//! `--cli growth-status`: machine-readable lines for the terminal dashboard (page 5 GROWTH).
//! Cached 10 minutes in data/growth-status.txt so the dashboard (every 90 s) does not hammer
//! the APIs. Lines (tab separated):
//!   digest  <line of the status message that Telegram gets>
//!   search  <google|bing> <shop> <phrase (numbers)>
//!   clarity <shop> <on|blocked|off> <detail>
//!   at      <UTC time the data was made>

use reqwest::Client;
use std::time::Duration;

/// Clarity project ids (public: they are in each site's page code).
fn clarity_id(shop: &str) -> &'static str {
    if shop == "parent" { "zmzqhklpdx" } else { "zmzq7tjis4" }
}

/// Pure helper (tested): Telegram HTML -> plain text lines.
pub fn strip_html(s: &str) -> Vec<String> {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&").lines().map(|l| l.to_string()).collect()
}

/// Pure helper (tested): plain ASCII for the dashboard (Windows PowerShell 5.1 shows emoji badly).
pub fn ascii(s: &str) -> String {
    let map = [
        ("\u{1F7E2}", "[OK]"),
        ("\u{1F7E1}", "[!]"),
        ("\u{1F534}", "[X]"),
        ("\u{2705}", "+"),
        ("\u{274C}", "x"),
        ("\u{26A0}\u{FE0F}", "!"),
        ("\u{26A0}", "!"),
        ("\u{23ED}", ">>"),
        ("\u{1F4E6}", "#"),
        ("\u{1F4C8}", "^"),
        ("\u{2022}", "-"),
        ("\u{00B7}", "-"),
        ("\u{00D7}", "x"),
        ("\u{2026}", "..."),
    ];
    let mut t = s.to_string();
    for (a, b) in map {
        t = t.replace(a, b);
    }
    t.chars().filter(|c| c.is_ascii()).collect()
}

/// Pure helper (tested): is Clarity really running? (script id in the page code AND allowed by CSP)
pub fn clarity_state(js_has_id: bool, csp: Option<&str>) -> (&'static str, &'static str) {
    let allowed = csp.map(|c| c.contains("clarity.ms")).unwrap_or(true);
    match (js_has_id, allowed) {
        (true, true) => ("on", "script loads, Clarity can record"),
        (true, false) => ("blocked", "id set but the site's CSP blocks clarity.ms"),
        (false, _) => ("off", "VITE_CLARITY_ID not in the live build"),
    }
}

async fn clarity(client: &Client, shop: &str, site: &str) -> String {
    let Ok(r) = client.get(site).timeout(Duration::from_secs(15)).send().await else {
        return format!("clarity\t{}\toff\tsite not reachable", shop);
    };
    let csp = r.headers().get("content-security-policy").and_then(|v| v.to_str().ok()).map(String::from);
    let html = r.text().await.unwrap_or_default();
    let mut has = html.contains(clarity_id(shop));
    if !has {
        if let Some(js) = html.split('"').find(|p| p.starts_with("/assets/index-") && p.ends_with(".js")) {
            if let Ok(r) = client.get(format!("{}{}", site.trim_end_matches('/'), js)).timeout(Duration::from_secs(15)).send().await {
                has = r.text().await.unwrap_or_default().contains(clarity_id(shop));
            }
        }
    }
    let (st, why) = clarity_state(has, csp.as_deref());
    format!("clarity\t{}\t{}\t{}", shop, st, why)
}

pub async fn status(client: &Client) -> Result<String, String> {
    let path = crate::models::project_root().unwrap_or_default().join("data").join("growth-status.txt");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.modified().ok().and_then(|m| m.elapsed().ok()).map(|e| e.as_secs() < 600).unwrap_or(false) {
            if let Ok(t) = std::fs::read_to_string(&path) {
                return Ok(t);
            }
        }
    }
    let mut lines = Vec::new();
    match crate::digest::run(client, 6, false).await {
        Ok(t) => lines.extend(strip_html(&t).into_iter().map(|l| format!("digest\t{}", ascii(&l)))),
        Err(e) => lines.push(format!("digest\tcould not build: {}", e)),
    }
    for shop in crate::models::active_shops() {
        for q in crate::google_search::own_queries(client, shop.id, 5).await {
            lines.push(format!("search\tgoogle\t{}\t{}", shop.id, q));
        }
        for q in crate::bing::own_queries(client, shop.id, 3).await {
            lines.push(format!("search\tbing\t{}\t{}", shop.id, q));
        }
        lines.push(clarity(client, shop.id, shop.website()).await);
    }
    lines.push(format!("at\t{}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")));
    let text = lines.join("\n");
    let _ = std::fs::write(&path, &text);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_lines_and_clarity() {
        assert_eq!(strip_html("🟢 <b>All good</b>\n<i>a &amp; b</i>"), vec!["🟢 All good".to_string(), "a & b".to_string()]);
        assert_eq!(ascii("\u{1F7E2} All good \u{00B7} 6 h"), "[OK] All good - 6 h");
        assert_eq!(ascii("\u{26A0}\u{FE0F} Bing (\u{00D7}2)"), "! Bing (x2)");
        assert_eq!(clarity_state(true, Some("script-src 'self' https://www.clarity.ms")).0, "on");
        assert_eq!(clarity_state(true, Some("script-src 'self'")).0, "blocked");
        assert_eq!(clarity_state(false, None).0, "off");
    }
}
