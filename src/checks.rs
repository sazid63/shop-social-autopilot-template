// =============================================================================
// checks.rs - "do my keys actually work?"  Read-only calls only: nothing is
// posted, nothing is changed. Used by:  --cli check-keys   and Telegram /keys.
// Key values are never printed (only the first 4 characters of a key).
// =============================================================================

use crate::oauth::{env, upper};
use reqwest::Client;

#[derive(Clone, Debug, PartialEq)]
pub enum Level {
    Ok,
    /// Optional or not set up yet - fine to leave for later.
    Todo,
    /// Set but not working (or required and missing).
    Bad,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub group: &'static str,
    pub name: String,
    pub level: Level,
    pub detail: String,
}

fn row(group: &'static str, name: &str, level: Level, detail: impl Into<String>) -> Row {
    Row { group, name: name.to_string(), level, detail: detail.into() }
}

pub fn first4(key: &str) -> String {
    format!("{}...", key.chars().take(4).collect::<String>())
}

async fn json_get(client: &Client, url: &str, headers: &[(&str, String)]) -> Result<(u16, serde_json::Value), String> {
    let mut r = client.get(url).timeout(std::time::Duration::from_secs(25));
    for (k, v) in headers {
        r = r.header(*k, v);
    }
    let resp = r.send().await.map_err(|e| format!("cannot reach the service ({})", e.without_url()))?;
    let s = resp.status().as_u16();
    Ok((s, resp.json().await.unwrap_or(serde_json::Value::Null)))
}

fn missing(group: &'static str, name: &str, hint: &str) -> Row {
    row(group, name, Level::Todo, format!("not set - {}", hint))
}

async fn research_rows(client: &Client) -> Vec<Row> {
    let mut out = Vec::new();
    // Gemini
    let keys = crate::research::collect_provider_keys("GEMINI");
    if keys.is_empty() {
        out.push(Row { level: Level::Bad, ..missing("Research", "GEMINI", "free key at aistudio.google.com (main research AI)") });
    } else {
        for (i, k) in keys.iter().enumerate() {
            let name = if keys.len() > 1 { format!("GEMINI #{}", i + 1) } else { "GEMINI".to_string() };
            match json_get(client, "https://generativelanguage.googleapis.com/v1beta/models?pageSize=200", &[("x-goog-api-key", k.clone())]).await {
                Ok((200, v)) => {
                    let n = v["models"].as_array().map(|a| a.len()).unwrap_or(0);
                    let has = |m: &str| v["models"].as_array().map(|a| a.iter().any(|x| x["name"].as_str() == Some(m))).unwrap_or(false);
                    let ok = has("models/gemini-flash-lite-latest") || has("models/gemini-flash-latest");
                    out.push(row("Research", &name, if ok { Level::Ok } else { Level::Bad }, format!("{} works, {} models visible{}", first4(k), n, if ok { "" } else { " but no flash model" })));
                }
                Ok((s, v)) => out.push(row("Research", &name, Level::Bad, format!("HTTP {} {}", s, v["error"]["message"].as_str().unwrap_or("")))),
                Err(e) => out.push(row("Research", &name, Level::Bad, e)),
            }
        }
    }
    // Groq
    if let Some(k) = crate::research::collect_provider_keys("GROQ").first() {
        let want = std::env::var("GROQ_MODEL").ok().filter(|m| !m.trim().is_empty()).unwrap_or_else(|| "openai/gpt-oss-120b".to_string());
        match json_get(client, "https://api.groq.com/openai/v1/models", &[("Authorization", format!("Bearer {}", k))]).await {
            Ok((200, v)) => {
                let found = v["data"].as_array().map(|a| a.iter().any(|m| m["id"].as_str() == Some(want.as_str()))).unwrap_or(false);
                out.push(row("Research", "GROQ", if found { Level::Ok } else { Level::Bad }, if found { format!("{} works, model {} exists", first4(k), want) } else { format!("key works but model '{}' does not exist - set GROQ_MODEL", want) }));
            }
            Ok((s, _)) => out.push(row("Research", "GROQ", Level::Bad, format!("HTTP {} (key rejected?)", s))),
            Err(e) => out.push(row("Research", "GROQ", Level::Bad, e)),
        }
    } else {
        out.push(missing("Research", "GROQ", "free backup, console.groq.com"));
    }
    // OpenRouter
    if let Some(k) = crate::research::collect_provider_keys("OPENROUTER").first() {
        match json_get(client, "https://openrouter.ai/api/v1/models", &[("Authorization", format!("Bearer {}", k))]).await {
            Ok((200, v)) => {
                let free = crate::research::pick_free_models(&v, 50).len();
                out.push(row("Research", "OPENROUTER", if free > 0 { Level::Ok } else { Level::Bad }, format!("{} works, {} free models available", first4(k), free)));
            }
            Ok((s, _)) => out.push(row("Research", "OPENROUTER", Level::Bad, format!("HTTP {}", s))),
            Err(e) => out.push(row("Research", "OPENROUTER", Level::Bad, e)),
        }
    } else {
        out.push(missing("Research", "OPENROUTER", "free backup, openrouter.ai/keys"));
    }
    // DeepSeek (has no free tier)
    if let Some(k) = crate::research::collect_provider_keys("DEEPSEEK").first() {
        match json_get(client, "https://api.deepseek.com/user/balance", &[("Authorization", format!("Bearer {}", k))]).await {
            Ok((200, v)) => {
                let ok = v["is_available"].as_bool().unwrap_or(false);
                out.push(row("Research", "DEEPSEEK", if ok { Level::Ok } else { Level::Todo }, if ok { "works".to_string() } else { "key is valid but the balance is $0 (DeepSeek has no free tier) - it is skipped".to_string() }));
            }
            Ok((s, _)) => out.push(row("Research", "DEEPSEEK", Level::Bad, format!("HTTP {}", s))),
            Err(e) => out.push(row("Research", "DEEPSEEK", Level::Bad, e)),
        }
    }
    // Cohere
    if let Some(k) = crate::research::collect_provider_keys("COHERE").first() {
        let r = client.post("https://api.cohere.com/v1/check-api-key").bearer_auth(k).timeout(std::time::Duration::from_secs(25)).send().await;
        match r {
            Ok(resp) => {
                let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
                let ok = v["valid"].as_bool().unwrap_or(false);
                out.push(row("Research", "COHERE", if ok { Level::Ok } else { Level::Todo }, if ok { "works".to_string() } else { format!("{} is not a valid Cohere key (it is skipped) - get one at dashboard.cohere.com or delete COHERE_API_KEY", first4(k)) }));
            }
            Err(e) => out.push(row("Research", "COHERE", Level::Bad, e.without_url().to_string())),
        }
    }
    if let Some(k) = crate::research::collect_provider_keys("PERPLEXITY").first() {
        out.push(row("Research", "PERPLEXITY", Level::Ok, format!("{} is set (no free way to test it)", first4(k))));
    }
    out
}

async fn stock_rows(client: &Client) -> Vec<Row> {
    let mut out = Vec::new();
    if let Some(k) = crate::research::collect_provider_keys("PIXABAY").first() {
        match json_get(client, &format!("https://pixabay.com/api/videos/?key={}&q=nature&per_page=3", k), &[]).await {
            Ok((200, _)) => out.push(row("Videos", "PIXABAY", Level::Ok, format!("{} works", first4(k)))),
            Ok((s, _)) => out.push(row("Videos", "PIXABAY", Level::Bad, format!("HTTP {}", s))),
            Err(e) => out.push(row("Videos", "PIXABAY", Level::Bad, e)),
        }
    } else {
        out.push(missing("Videos", "PIXABAY", "free, pixabay.com/api/docs - second source of footage"));
    }
    match crate::video::find_ffmpeg() {
        Some(p) => out.push(row("Videos", "FFMPEG", Level::Ok, p.display().to_string())),
        None => out.push(row("Videos", "FFMPEG", Level::Bad, "not found - winget install Gyan.FFmpeg")),
    }
    out
}

async fn delivery_rows(client: &Client) -> Vec<Row> {
    let mut out = Vec::new();
    let (me, chat) = crate::telegram::live_check(client).await;
    match me {
        Ok(name) => out.push(row("Delivery", "TELEGRAM_BOT_TOKEN", Level::Ok, format!("bot {}", name))),
        Err(e) => out.push(row("Delivery", "TELEGRAM_BOT_TOKEN", Level::Bad, e)),
    }
    match chat {
        Ok(m) => out.push(row("Delivery", "TELEGRAM_CHAT_ID", Level::Ok, m)),
        Err(e) if e == "skipped" => {}
        Err(e) => out.push(row("Delivery", "TELEGRAM_CHAT_ID", Level::Bad, e)),
    }
    // n8n was removed on 1 Dec 2026 (YouTube posts from GitHub), so it is no longer checked.
    // Backblaze B2
    if let Some(b2) = crate::hosting::B2::from_env() {
        match crate::hosting::b2_check(client, &b2).await {
            Ok(m) => out.push(row("Delivery", "B2 (Instagram video links)", Level::Ok, m)),
            Err(e) => out.push(row("Delivery", "B2 (Instagram video links)", Level::Bad, e)),
        }
    }
    out
}

async fn platform_rows(client: &Client) -> Vec<Row> {
    let mut out = Vec::new();
    for shop in crate::models::active_shops().iter().map(|s| s.id) {
        let s = upper(shop);
        // Facebook: ask who the page is
        match (env(&format!("FB_PAGE_ID_{}", s)), env(&format!("FB_PAGE_TOKEN_{}", s))) {
            (Some(id), Some(tok)) => match json_get(client, &format!("https://graph.facebook.com/v21.0/{}?fields=name&access_token={}", id, tok), &[]).await {
                Ok((200, v)) => out.push(row("Platforms", &format!("Facebook {}", shop), Level::Ok, format!("page '{}'", v["name"].as_str().unwrap_or("?")))),
                Ok((_, v)) => out.push(row("Platforms", &format!("Facebook {}", shop), Level::Bad, v["error"]["message"].as_str().unwrap_or("refused").to_string())),
                Err(e) => out.push(row("Platforms", &format!("Facebook {}", shop), Level::Bad, e)),
            },
            _ => out.push(missing("Platforms", &format!("Facebook {}", shop), &format!("FB_PAGE_ID_{s}, FB_PAGE_TOKEN_{s}"))),
        }
        // Instagram
        match (env(&format!("IG_USER_ID_{}", s)), env(&format!("IG_TOKEN_{}", s)).or_else(|| env(&format!("FB_PAGE_TOKEN_{}", s)))) {
            (Some(id), Some(tok)) => match json_get(client, &format!("https://graph.facebook.com/v21.0/{}?fields=username&access_token={}", id, tok), &[]).await {
                Ok((200, v)) => out.push(row("Platforms", &format!("Instagram {}", shop), Level::Ok, format!("@{}", v["username"].as_str().unwrap_or("?")))),
                Ok((_, v)) => out.push(row("Platforms", &format!("Instagram {}", shop), Level::Bad, v["error"]["message"].as_str().unwrap_or("refused").to_string())),
                Err(e) => out.push(row("Platforms", &format!("Instagram {}", shop), Level::Bad, e)),
            },
            _ => out.push(missing("Platforms", &format!("Instagram {}", shop), &format!("IG_USER_ID_{s} (+ FB_PAGE_TOKEN_{s})"))),
        }
        // Pinterest
        match crate::oauth::access_token(client, "pinterest", shop).await {
            Ok(tok) => match json_get(client, "https://api.pinterest.com/v5/user_account", &[("Authorization", format!("Bearer {}", tok))]).await {
                Ok((200, v)) => {
                    let board = env(&format!("PINTEREST_BOARD_ID_{}", s)).is_some();
                    out.push(row("Platforms", &format!("Pinterest {}", shop), if board { Level::Ok } else { Level::Todo }, format!("account '{}'{}", v["username"].as_str().unwrap_or("?"), if board { "" } else { " - PINTEREST_BOARD_ID missing" })));
                }
                Ok((st, _)) => out.push(row("Platforms", &format!("Pinterest {}", shop), Level::Bad, format!("HTTP {} - run: --cli login pinterest {}", st, shop))),
                Err(e) => out.push(row("Platforms", &format!("Pinterest {}", shop), Level::Bad, e)),
            },
            Err(e) => out.push(row("Platforms", &format!("Pinterest {}", shop), Level::Todo, e)),
        }
        // Bluesky (log in only, posts nothing)
        match (env(&format!("BLUESKY_HANDLE_{}", s)), env(&format!("BLUESKY_APP_PASSWORD_{}", s))) {
            (Some(h), Some(p)) => {
                let pds = env("BLUESKY_PDS").unwrap_or_else(|| "https://bsky.social".to_string());
                let r = client
                    .post(format!("{}/xrpc/com.atproto.server.createSession", pds))
                    .json(&serde_json::json!({ "identifier": h.trim_start_matches('@'), "password": p }))
                    .send()
                    .await;
                match r {
                    Ok(r) if r.status().is_success() => out.push(row("Platforms", &format!("Bluesky {}", shop), Level::Ok, format!("@{}", h.trim_start_matches('@')))),
                    Ok(r) => out.push(row("Platforms", &format!("Bluesky {}", shop), Level::Bad, format!("login HTTP {} - check the app password", r.status().as_u16()))),
                    Err(e) => out.push(row("Platforms", &format!("Bluesky {}", shop), Level::Bad, e.without_url().to_string())),
                }
            }
            _ => out.push(missing("Platforms", &format!("Bluesky {}", shop), &format!("BLUESKY_HANDLE_{s} + BLUESKY_APP_PASSWORD_{s}"))),
        }
        // TikTok (no free read call without extra scopes: report the login state)
        match crate::oauth::access_token(client, "tiktok", shop).await {
            Ok(_) => out.push(row("Platforms", &format!("TikTok {}", shop), Level::Ok, "logged in (video goes to your TikTok inbox)")),
            Err(e) => out.push(row("Platforms", &format!("TikTok {}", shop), Level::Todo, e)),
        }
    }
    out
}

pub async fn run_all(client: &Client) -> Vec<Row> {
    let mut rows = Vec::new();
    let secrets = crate::secrets::file_path();
    rows.push(row("Setup", "secrets.env", if secrets.exists() { Level::Ok } else { Level::Todo }, secrets.display().to_string()));
    rows.push(row("Setup", "PUBLISH_MODE", Level::Ok, std::env::var("PUBLISH_MODE").unwrap_or_else(|_| "dry".into())));
    rows.extend(research_rows(client).await);
    rows.extend(stock_rows(client).await);
    rows.extend(delivery_rows(client).await);
    rows.extend(platform_rows(client).await);
    rows
}

pub fn render(rows: &[Row]) -> String {
    let mut s = String::new();
    let mut group = "";
    for r in rows {
        if r.group != group {
            group = r.group;
            s.push_str(&format!("\n== {} ==\n", group));
        }
        let tag = match r.level {
            Level::Ok => "[ OK ]",
            Level::Todo => "[todo]",
            Level::Bad => "[FAIL]",
        };
        s.push_str(&format!("{} {:<26} {}\n", tag, r.name, r.detail));
    }
    let ok = rows.iter().filter(|r| r.level == Level::Ok).count();
    let bad = rows.iter().filter(|r| r.level == Level::Bad).count();
    let todo = rows.iter().filter(|r| r.level == Level::Todo).count();
    s.push_str(&format!("\n{} working, {} to do later, {} broken\n", ok, todo, bad));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_masked_and_report_is_grouped() {
        assert_eq!(first4("abcdefgh"), "abcd...");
        let rows = vec![row("A", "x", Level::Ok, "fine"), row("A", "y", Level::Bad, "broken"), row("B", "z", Level::Todo, "later")];
        let t = render(&rows);
        assert!(t.contains("== A ==") && t.contains("== B =="));
        assert!(t.contains("1 working, 1 to do later, 1 broken"));
        assert!(!t.contains("abcdefgh"));
    }
}
