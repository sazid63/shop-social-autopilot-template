// =============================================================================
// secrets.rs - one place for the owner's keys: `secrets.env` next to Cargo.toml.
//
// Format: one `NAME=value` per line, `#` starts a comment, quotes are optional.
// A real environment variable always wins over the file, so `setx` still works.
// The file is never printed and is ignored by git (see .gitignore).
// =============================================================================

use std::collections::HashMap;

/// Parse the text of a secrets file. Pure function (easy to test).
pub fn parse(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else { continue };
        let key = k.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let mut val = v.trim();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"')) || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = &val[1..val.len() - 1];
        }
        if !val.is_empty() {
            out.insert(key.to_string(), val.to_string());
        }
    }
    out
}

pub fn file_path() -> std::path::PathBuf {
    crate::models::project_root().unwrap_or_default().join("secrets.env")
}

/// Load secrets.env into this process (only names that are not already set).
/// Returns how many names were added.
pub fn load() -> usize {
    let Ok(text) = std::fs::read_to_string(file_path()) else { return 0 };
    let mut added = 0;
    for (k, v) in parse(&text) {
        if std::env::var(&k).map(|x| x.trim().is_empty()).unwrap_or(true) {
            // SAFETY: called once at start-up, before any other thread is running.
            unsafe { std::env::set_var(&k, &v) };
            added += 1;
        }
    }
    added
}

/// Make sure SMA_WEBHOOK_SECRET exists: the Cloudflare worker (`/webhooks/github`) checks it.
/// Created once (random), saved to secrets.env, never printed. Returns true when it was just created.
pub fn ensure_webhook_secret() -> bool {
    if std::env::var("SMA_WEBHOOK_SECRET").map(|v| !v.trim().is_empty()).unwrap_or(false) {
        return false;
    }
    let secret = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    if save_value("SMA_WEBHOOK_SECRET", &secret).is_ok() {
        // SAFETY: called at start-up before other threads exist.
        unsafe { std::env::set_var("SMA_WEBHOOK_SECRET", &secret) };
        return true;
    }
    false
}

/// Add or replace one line in secrets.env (used for generated values and /addkey).
pub fn save_value(name: &str, value: &str) -> Result<(), String> {
    let path = file_path();
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut done = false;
    for l in old.lines() {
        let t = l.trim();
        if !t.starts_with('#') && t.split_once('=').map(|(k, _)| k.trim() == name).unwrap_or(false) {
            if !done {
                lines.push(format!("{}={}", name, value));
                done = true;
            }
        } else {
            lines.push(l.to_string());
        }
    }
    if !done {
        lines.push(format!("{}={}", name, value));
    }
    std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| format!("could not write secrets.env: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_quotes_and_blanks() {
        let m = parse("# hi\n\nA=1\n B = \"two\" \nexport C='3'\nD=\nbad line\n1X=no ok\n");
        assert_eq!(m.get("A").unwrap(), "1");
        assert_eq!(m.get("B").unwrap(), "two");
        assert_eq!(m.get("C").unwrap(), "3");
        assert!(!m.contains_key("D"));
        assert!(m.contains_key("1X")); // digits allowed, only symbols are rejected
        assert_eq!(m.len(), 4);
    }
}
