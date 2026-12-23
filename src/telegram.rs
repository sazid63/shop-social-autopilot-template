// ============================================================================
// telegram.rs — your remote control + the "post it by hand" delivery channel.
//
// SECURITY (the old bot had none):
//   * Only the chat in TELEGRAM_CHAT_ID is obeyed. Anyone else who finds the
//     bot gets one polite refusal and nothing else.
//   * No command can change the chat id. (The old bot let any user send a
//     number and take over your notifications.)
//   * Bot errors never print the bot token.
// ============================================================================

use serde::Deserialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::PipelineState;

// -----------------------------------------------------------------------------
// State held by Tauri
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct TelegramBotState {
    pub running: Arc<AtomicBool>,
    pub join_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl TelegramBotState {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

// -----------------------------------------------------------------------------
// Config
// -----------------------------------------------------------------------------

fn token() -> Option<String> {
    std::env::var("TELEGRAM_BOT_TOKEN").ok().filter(|t| !t.trim().is_empty())
}

fn owner_chat_id() -> Option<i64> {
    std::env::var("TELEGRAM_CHAT_ID").ok().and_then(|s| s.trim().parse::<i64>().ok())
}

fn base_url() -> String {
    std::env::var("TELEGRAM_API_BASE").unwrap_or_else(|_| "https://api.telegram.org".to_string())
}

pub fn is_configured() -> bool {
    token().is_some() && owner_chat_id().is_some()
}

// -----------------------------------------------------------------------------
// Sending (used by the bot AND by publish.rs for manual delivery)
// -----------------------------------------------------------------------------

pub async fn send_text(client: &reqwest::Client, chat_id: i64, text: &str) -> Result<(), String> {
    let token = token().ok_or("TELEGRAM_BOT_TOKEN not set")?;
    let text: String = text.chars().take(4000).collect();
    let resp = client
        .post(format!("{}/bot{}/sendMessage", base_url(), token))
        .json(&serde_json::json!({ "chat_id": chat_id, "text": text, "parse_mode": "HTML", "disable_web_page_preview": true }))
        .send()
        .await
        .map_err(|e| format!("Telegram send failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Telegram answered {}: {}", status, body.chars().take(200).collect::<String>()));
    }
    Ok(())
}

/// Send a video file to the owner with a caption (max ~1000 characters).
pub async fn send_video(client: &reqwest::Client, path: &Path, caption: &str) -> Result<(), String> {
    let token = token().ok_or("TELEGRAM_BOT_TOKEN not set")?;
    let chat = owner_chat_id().ok_or("TELEGRAM_CHAT_ID not set")?;
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read video: {}", e))?;
    if bytes.len() > 49 * 1024 * 1024 {
        return Err("video is bigger than Telegram's 50 MB bot limit".to_string());
    }
    let part = reqwest::multipart::Part::bytes(bytes)
        .file_name("video.mp4")
        .mime_str("video/mp4")
        .map_err(|e| e.to_string())?;
    let form = reqwest::multipart::Form::new()
        .text("chat_id", chat.to_string())
        .text("caption", caption.chars().take(1024).collect::<String>())
        .text("supports_streaming", "true")
        .part("video", part);
    let resp = client
        .post(format!("{}/bot{}/sendVideo", base_url(), token))
        .multipart(form)
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| format!("Telegram video upload failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Telegram answered {}: {}", status, body.chars().take(200).collect::<String>()));
    }
    Ok(())
}

/// Problem for the owner. Not sent now: queued in storage `alerts/` and folded into the
/// 6-hourly status message (`--cli digest`). Never fails.
pub async fn alert(client: &reqwest::Client, text: &str) {
    queue(client, "problem", text).await
}

/// Report for the owner (e.g. weekly post stats). Queued like `alert`, shown in the next digest.
pub async fn report(client: &reqwest::Client, text: &str) {
    queue(client, "report", text).await
}

/// Put a note in the digest queue. Falls back to sending it straight away only when no
/// storage is configured (so nothing is ever lost).
pub async fn queue(client: &reqwest::Client, kind: &str, text: &str) {
    let now = chrono::Utc::now();
    let body = serde_json::json!({ "at": now.to_rfc3339(), "kind": kind, "text": text });
    if let Some(b2) = crate::hosting::B2::from_env() {
        let key = format!("alerts/{}-{}.json", now.format("%Y%m%dT%H%M%S"), &uuid::Uuid::new_v4().simple().to_string()[..6]);
        match crate::hosting::b2_put_bytes(client, &b2, body.to_string().into_bytes(), &key, "application/json").await {
            Ok(()) => return,
            Err(e) => crate::logger::warn(&format!("telegram: could not queue note ({}); sending now", e)),
        }
    }
    let prefix = if kind == "report" { "📊 SMA: " } else { "⚠️ SMA: " };
    to_owner(client, prefix, "SMA", text).await
}

/// Send straight to the owner now (only the digest itself and the no-storage fallback use this).
pub async fn send_owner_html(client: &reqwest::Client, html: &str) -> Result<(), String> {
    let chat = owner_chat_id().ok_or("TELEGRAM_CHAT_ID not set")?;
    send_text(client, chat, html).await
}

async fn to_owner(client: &reqwest::Client, prefix: &str, title: &str, text: &str) {
    let text: String = text.chars().take(3500).collect();
    if let Some(chat) = owner_chat_id() {
        match send_text(client, chat, &format!("{}{}", prefix, escape_fit(&text, 3800))).await {
            Ok(_) => return,
            // Bot token missing or refused: fall through to the worker, which owns its own bot.
            Err(e) => crate::logger::warn(&format!("telegram: direct send failed ({}); trying the worker", e)),
        }
    }
    let secret = std::env::var("CRON_SECRET").unwrap_or_default();
    let base = std::env::var("SMA_WORKER_URL").unwrap_or_default();
    if secret.trim().is_empty() || base.trim().is_empty() {
        crate::logger::warn("telegram: alert not sent (no working bot and no CRON_SECRET)");
        return;
    }
    let body = serde_json::json!({ "title": title, "text": text });
    match client
        .post(format!("{}/alert", base.trim_end_matches('/')))
        .header("X-Cron-Secret", secret.trim())
        .json(&body)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => crate::logger::warn(&format!("telegram: worker alert answered {}", r.status().as_u16())),
        Err(e) => crate::logger::warn(&format!("telegram: worker alert failed: {}", e.without_url())),
    }
}

/// Pure helper (tested): HTML-escape `s` but stop before the escaped text passes `max`
/// characters, so a "&amp;" is never cut in half (Telegram refuses broken HTML).
pub fn escape_fit(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    for c in s.chars() {
        let piece = match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            _ => c.to_string(),
        };
        let len = piece.chars().count();
        if n + len > max {
            break;
        }
        n += len;
        out.push_str(&piece);
    }
    out
}

#[test]
fn escape_fit_never_cuts_an_entity() {
    assert_eq!(escape_fit("a&b", 3), "a");
    assert_eq!(escape_fit("a&b", 6), "a&amp;");
    assert_eq!(escape_fit("<x>", 100), "&lt;x&gt;");
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Tell the owner something once per day per `key` (from async code).
pub async fn notify_once(client: &reqwest::Client, key: &str, text: &str) {
    static SENT: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let tag = format!("{}:{}", crate::store::today(), key);
    {
        let mut sent = SENT.lock().unwrap_or_else(|p| p.into_inner());
        if sent.contains(&tag) {
            return;
        }
        sent.push(tag);
    }
    queue(client, "problem", text).await;
}

/// Tell the owner something (from plain threads such as the scheduler).
pub fn notify_blocking(text: &str) {
    let client = crate::runtime::http_client();
    crate::runtime::block_on(queue(&client, "problem", text));
}

// -----------------------------------------------------------------------------
// Incoming messages
// -----------------------------------------------------------------------------

#[derive(Deserialize, Clone)]
struct Update {
    update_id: i64,
    message: Option<Message>,
}

#[derive(Deserialize, Clone)]
struct Message {
    message_id: i64,
    chat: Chat,
    text: Option<String>,
}

#[derive(Deserialize, Clone)]
struct Chat {
    id: i64,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn status_icon(s: &str) -> &'static str {
    match s {
        "complete" | "posted" => "✅",
        "manual" => "📲",
        "scheduled" | "pending" => "⏳",
        "generating" => "🔄",
        "failed" => "❌",
        _ => "•",
    }
}

/// True while a /run-now cycle is running.
static CYCLE_RUNNING: AtomicBool = AtomicBool::new(false);

const HELP: &str = "<b>🤖 Social Media Automation</b>\n\n\
/status — what is happening now\n\
/pause — pause the automation (also /stop)\n\
/resume — continue\n\
/run-now — research, make videos and schedule right now\n\
/videos — today's videos\n\
/publish — today's posts\n\
/schedule — posting times\n\
/report — daily report\n\
/config — which keys are set\n\
/addkey PROVIDER KEY — add another free account\n\
/keys — rotating accounts";

// -----------------------------------------------------------------------------
// Poller
// -----------------------------------------------------------------------------

// -----------------------------------------------------------------------------
// Tauri commands
// -----------------------------------------------------------------------------

/// Ask Telegram who the bot is and whether the owner chat can be reached.
/// Returns (bot username or error, chat result). Used by the dashboard and check-keys.
pub async fn live_check(client: &reqwest::Client) -> (Result<String, String>, Result<String, String>) {
    let Some(tok) = token() else {
        return (Err("TELEGRAM_BOT_TOKEN not set".into()), Err("skipped".into()));
    };
    let me = match client.get(format!("{}/bot{}/getMe", base_url(), tok)).send().await {
        Ok(r) if r.status().is_success() => {
            let v: serde_json::Value = r.json().await.unwrap_or(serde_json::Value::Null);
            Ok(format!("@{}", v["result"]["username"].as_str().unwrap_or("?")))
        }
        Ok(r) => Err(format!("token rejected (HTTP {})", r.status().as_u16())),
        Err(e) => Err(format!("cannot reach Telegram ({})", e.without_url())),
    };
    let chat = match owner_chat_id() {
        None => Err("TELEGRAM_CHAT_ID not set".to_string()),
        Some(id) if me.is_ok() => {
            match client.get(format!("{}/bot{}/getChat?chat_id={}", base_url(), tok, id)).send().await {
                Ok(r) if r.status().is_success() => Ok("chat reachable".to_string()),
                Ok(r) if r.status().as_u16() == 400 => Err(
                    "chat not found - open the bot in Telegram and press Start (or the chat id is wrong: run --cli telegram-find-chat)".to_string(),
                ),
                Ok(r) => Err(format!("HTTP {}", r.status().as_u16())),
                Err(e) => Err(format!("cannot reach Telegram ({})", e.without_url())),
            }
        }
        Some(_) => Err("skipped".to_string()),
    };
    (me, chat)
}

/// Print the chat ids that wrote to the bot (so the owner can find the right TELEGRAM_CHAT_ID).
/// Only works while the app is NOT running (two readers would fight over the messages).
pub async fn find_chats(client: &reqwest::Client) -> Result<Vec<String>, String> {
    let tok = token().ok_or("TELEGRAM_BOT_TOKEN not set")?;
    let v: serde_json::Value = client
        .get(format!("{}/bot{}/getUpdates?limit=50&timeout=0", base_url(), tok))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if v["ok"].as_bool() != Some(true) {
        return Err(format!("Telegram said: {}", v["description"].as_str().unwrap_or("not ok (is the app running?)")));
    }
    let mut seen: Vec<String> = Vec::new();
    for u in v["result"].as_array().cloned().unwrap_or_default() {
        let c = &u["message"]["chat"];
        if let Some(id) = c["id"].as_i64() {
            let line = format!("{} ({} {})", id, c["type"].as_str().unwrap_or("?"), c["first_name"].as_str().unwrap_or(""));
            if !seen.contains(&line) { seen.push(line); }
        }
    }
    Ok(seen)
}
