// =============================================================================
// oauth.rs - saved logins for Pinterest, TikTok and YouTube (they hand out short-lived
// tokens that must be renewed), plus a one-time "log in" helper.
//
// Tokens live in data/tokens.json. After you log in once with
//     social-media-automation.exe --cli login pinterest beauty
// the app renews the token by itself. (A fixed token can also be pasted into
// secrets.env as PINTEREST_TOKEN_BEAUTY / TIKTOK_TOKEN_BEAUTY - it then never renews.)
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

static TOKEN_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Token {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    /// Unix seconds when the access token stops working (0 = unknown).
    #[serde(default)]
    pub expires_at: i64,
}

pub fn upper(shop: &str) -> String {
    shop.to_uppercase()
}

pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn path() -> std::path::PathBuf {
    crate::models::project_root().unwrap_or_default().join("data").join("tokens.json")
}

fn key(platform: &str, shop: &str) -> String {
    format!("{}:{}", platform, shop)
}

fn read_all() -> HashMap<String, Token> {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn load(platform: &str, shop: &str) -> Option<Token> {
    let _g = TOKEN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    read_all().get(&key(platform, shop)).cloned()
}

pub fn save(platform: &str, shop: &str, t: &Token) -> Result<(), String> {
    let _g = TOKEN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut all = read_all();
    all.insert(key(platform, shop), t.clone());
    let p = path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

/// Pure helper (tested): still good for at least `margin` seconds?
pub fn is_fresh(t: &Token, now: i64, margin: i64) -> bool {
    !t.access_token.is_empty() && (t.expires_at == 0 || t.expires_at - now > margin)
}

/// Pure helper (tested): read {access_token, refresh_token, expires_in} from a token answer.
pub fn parse_token_answer(v: &serde_json::Value, now: i64, old_refresh: &str) -> Option<Token> {
    let access = v["access_token"].as_str().or(v["data"]["access_token"].as_str())?.to_string();
    let refresh = v["refresh_token"].as_str().or(v["data"]["refresh_token"].as_str()).unwrap_or(old_refresh).to_string();
    let ttl = v["expires_in"].as_i64().or(v["data"]["expires_in"].as_i64()).unwrap_or(0);
    Some(Token { access_token: access, refresh_token: refresh, expires_at: if ttl > 0 { now + ttl } else { 0 } })
}

fn app_keys(platform: &str, shop: &str) -> Result<(String, String), String> {
    let (id, secret) = match platform {
        "pinterest" => ("PINTEREST_APP_ID".to_string(), "PINTEREST_APP_SECRET".to_string()),
        "tiktok" => ("TIKTOK_CLIENT_KEY".to_string(), "TIKTOK_CLIENT_SECRET".to_string()),
        // YouTube: one Google app per shop.
        "youtube" => (format!("YOUTUBE_OAUTH_CLIENT_ID_{}", upper(shop)), format!("YOUTUBE_OAUTH_CLIENT_SECRET_{}", upper(shop))),
        // Google Search Console: one Google app (the OpenSEO one) for both sites; shop is "all".
        "gsc" => ("GSC_OAUTH_CLIENT_ID".to_string(), "GSC_OAUTH_CLIENT_SECRET".to_string()),
        other => return Err(format!("unknown platform {}", other)),
    };
    Ok((env(&id).ok_or(format!("{} not set", id))?, env(&secret).ok_or(format!("{} not set", secret))?))
}

async fn token_request(client: &reqwest::Client, platform: &str, shop: &str, form: Vec<(&str, String)>) -> Result<serde_json::Value, String> {
    let (id, secret) = app_keys(platform, shop)?;
    let req = if platform == "youtube" || platform == "gsc" {
        let mut f = form;
        f.push(("client_id", id));
        f.push(("client_secret", secret));
        client.post("https://oauth2.googleapis.com/token").form(&f)
    } else if platform == "pinterest" {
        client.post("https://api.pinterest.com/v5/oauth/token").basic_auth(&id, Some(&secret)).form(&form)
    } else {
        let mut f = form;
        f.push(("client_key", id));
        f.push(("client_secret", secret));
        client.post("https://open.tiktokapis.com/v2/oauth/token/").form(&f)
    };
    let resp = req.send().await.map_err(|e| format!("{} login service not reachable ({})", platform, e.without_url()))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() || v["access_token"].is_null() && v["data"]["access_token"].is_null() {
        let why = v["message"].as_str().or(v["error_description"].as_str()).or(v["error"].as_str()).unwrap_or("login refused");
        return Err(format!("{}: HTTP {} {}", platform, status.as_u16(), why));
    }
    Ok(v)
}

/// A working access token for this platform and shop, renewed automatically.
pub async fn access_token(client: &reqwest::Client, platform: &str, shop: &str) -> Result<String, String> {
    if let Some(t) = env(&format!("{}_TOKEN_{}", platform.to_uppercase(), upper(shop))) {
        return Ok(t);
    }
    let now = chrono::Utc::now().timestamp();
    // GitHub: a long-lived refresh token as a secret (Google's never changes), renewed every run.
    if let Some(r) = env(&format!("{}_REFRESH_TOKEN_{}", platform.to_uppercase(), upper(shop))) {
        let v = token_request(client, platform, shop, vec![("grant_type", "refresh_token".into()), ("refresh_token", r.clone())]).await?;
        return parse_token_answer(&v, now, &r).map(|t| t.access_token).ok_or_else(|| "login answer had no token".to_string());
    }
    let Some(saved) = load(platform, shop) else {
        return Err(format!("{} is not connected for {} (run: --cli login {} {})", platform, shop, platform, shop));
    };
    if is_fresh(&saved, now, 300) {
        return Ok(saved.access_token);
    }
    if saved.refresh_token.is_empty() {
        return Err(format!("{} login for {} expired (run: --cli login {} {})", platform, shop, platform, shop));
    }
    let v = token_request(
        client,
        platform,
        shop,
        vec![("grant_type", "refresh_token".into()), ("refresh_token", saved.refresh_token.clone())],
    )
    .await?;
    let fresh = parse_token_answer(&v, now, &saved.refresh_token).ok_or("login answer had no token")?;
    save(platform, shop, &fresh)?;
    crate::logger::info(&format!("oauth: renewed the {} login for {}", platform, shop));
    Ok(fresh.access_token)
}

// -----------------------------------------------------------------------------
// One-time login helper:  --cli login <pinterest|tiktok> <beauty|parent>
// -----------------------------------------------------------------------------

pub fn redirect_uri(platform: &str) -> String {
    let port = env("OAUTH_PORT").unwrap_or_else(|| "8765".to_string());
    format!("http://127.0.0.1:{}/callback/{}", port, platform)
}

pub fn authorize_url(platform: &str, client_id: &str, state: &str) -> String {
    let redirect = urlencoding::encode(&redirect_uri(platform)).into_owned();
    match platform {
        // offline + consent = Google hands out a refresh token that keeps working.
        "youtube" => format!(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}",
            client_id,
            redirect,
            urlencoding::encode("https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.readonly"),
            state
        ),
        "gsc" => format!(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}",
            client_id,
            redirect,
            urlencoding::encode("https://www.googleapis.com/auth/webmasters"),
            state
        ),
        "pinterest" => format!(
            "https://www.pinterest.com/oauth/?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}",
            client_id,
            redirect,
            urlencoding::encode("boards:read,pins:read,pins:write,user_accounts:read"),
            state
        ),
        _ => format!(
            "https://www.tiktok.com/v2/auth/authorize/?client_key={}&scope={}&response_type=code&redirect_uri={}&state={}",
            client_id,
            urlencoding::encode("user.info.basic,video.upload"),
            redirect,
            state
        ),
    }
}

/// Pure helper (tested): the `code` and `state` of "GET /callback/x?code=..&state=.. HTTP/1.1".
pub fn parse_callback(request_line: &str) -> Option<(String, String)> {
    let target = request_line.split_whitespace().nth(1)?;
    let query = target.split_once('?')?.1;
    let mut code = None;
    let mut state = String::new();
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        let v = urlencoding::decode(v).map(|c| c.into_owned()).unwrap_or_else(|_| v.to_string());
        match k {
            "code" => code = Some(v),
            "state" => state = v,
            _ => {}
        }
    }
    Some((code?, state))
}

pub fn login(platform: &str, shop: &str) -> Result<String, String> {
    use std::io::{BufRead, BufReader, Write};
    if !["pinterest", "tiktok", "youtube", "gsc"].contains(&platform) {
        return Err("usage: --cli login <pinterest|tiktok|youtube> <beauty|parent>  or  --cli login gsc all".to_string());
    }
    let (client_id, _) = app_keys(platform, shop)?;
    let state = uuid::Uuid::new_v4().simple().to_string();
    let port = env("OAUTH_PORT").unwrap_or_else(|| "8765".to_string());
    let listener = std::net::TcpListener::bind(format!("127.0.0.1:{}", port)).map_err(|e| format!("port {} is busy: {}", port, e))?;
    let url = authorize_url(platform, &client_id, &state);
    println!("\nOpen this address in your browser, log in, and press Allow:\n\n{}\n", url);
    println!("Make sure this redirect address is registered in the {} developer app:\n{}\n", platform, redirect_uri(platform));
    // Select your own browser profile explicitly if needed.
    let profile = env("LOGIN_CHROME_PROFILE").unwrap_or_else(|| "Default".into());
    let chrome = "C:/Program Files/Google/Chrome/Application/chrome.exe";
    if std::path::Path::new(chrome).exists() {
        println!("Opening it in Chrome profile '{}'.", profile);
        let _ = std::process::Command::new(chrome).arg(format!("--profile-directory={}", profile)).arg(&url).spawn();
    } else {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url.replace('&', "^&")]).spawn();
    }
    println!("Waiting for you (5 minutes)...");
    listener.set_nonblocking(false).ok();
    let (code, got_state) = loop {
        let (mut stream, _) = listener.accept().map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).ok();
        let parsed = parse_callback(&line);
        let page = "<html><body style='font-family:sans-serif'><h2>You can close this window.</h2></body></html>";
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", page.len(), page);
        if let Some(p) = parsed {
            break p;
        }
    };
    if got_state != state {
        return Err("the answer did not match this login (state differs) - nothing was saved".to_string());
    }
    let client = crate::runtime::http_client();
    let v = crate::runtime::block_on(token_request(
        &client,
        platform,
        shop,
        vec![
            ("grant_type", "authorization_code".into()),
            ("code", code),
            ("redirect_uri", redirect_uri(platform)),
        ],
    ))?;
    let t = parse_token_answer(&v, chrono::Utc::now().timestamp(), "").ok_or("login answer had no token")?;
    save(platform, shop, &t)?;
    Ok(format!("{} is now connected for {} (renews by itself).", platform, shop))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_answers_are_read_both_shapes() {
        let a = serde_json::json!({"access_token":"A","refresh_token":"R","expires_in":100});
        assert_eq!(parse_token_answer(&a, 1000, "").unwrap(), Token { access_token: "A".into(), refresh_token: "R".into(), expires_at: 1100 });
        let b = serde_json::json!({"data":{"access_token":"A2","expires_in":0}});
        let t = parse_token_answer(&b, 1000, "OLD").unwrap();
        assert_eq!((t.access_token.as_str(), t.refresh_token.as_str(), t.expires_at), ("A2", "OLD", 0));
        assert!(parse_token_answer(&serde_json::json!({}), 0, "").is_none());
    }

    #[test]
    fn freshness_has_a_margin() {
        let t = Token { access_token: "x".into(), refresh_token: String::new(), expires_at: 1000 };
        assert!(is_fresh(&t, 600, 300));
        assert!(!is_fresh(&t, 800, 300));
        assert!(is_fresh(&Token { access_token: "x".into(), ..Default::default() }, 9999, 300));
        assert!(!is_fresh(&Token::default(), 0, 0));
    }

    #[test]
    fn callback_line_is_parsed() {
        let (c, s) = parse_callback("GET /callback/tiktok?code=ab%2Bc&state=zz HTTP/1.1").unwrap();
        assert_eq!((c.as_str(), s.as_str()), ("ab+c", "zz"));
        assert!(parse_callback("GET /favicon.ico HTTP/1.1").is_none());
    }

    #[test]
    fn authorize_urls_name_the_right_scopes() {
        assert!(authorize_url("pinterest", "ID", "S").contains("pins%3Awrite") || authorize_url("pinterest", "ID", "S").contains("pins:write"));
        assert!(authorize_url("tiktok", "ID", "S").contains("video.upload"));
        let yt = authorize_url("youtube", "ID", "S");
        assert!(yt.contains("youtube.upload") && yt.contains("access_type=offline") && yt.contains("prompt=consent"));
    }
}
