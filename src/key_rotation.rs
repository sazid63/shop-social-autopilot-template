// =============================================================================
// key_rotation.rs - extra keys added from Telegram (/addkey PROVIDER KEY).
//
// Keys live in data/keys.json as {"GEMINI": ["key", "key2"], ...}. They are
// merged with the keys from secrets.env / Windows variables by
// research::collect_provider_keys, which rotates through all of them.
// (The old per-key "daily usage" counters were removed: they were never
// recorded, and a rate-limited key is simply skipped when the provider answers 429.)
// =============================================================================

use std::collections::HashMap;

fn keys_path() -> Result<std::path::PathBuf, String> {
    Ok(crate::models::project_root().map_err(|e| e.to_string())?.join("data").join("keys.json"))
}

/// Read keys.json. A missing file is fine; a corrupt one is an error (never overwritten).
fn read_all() -> Result<HashMap<String, Vec<String>>, String> {
    let path = keys_path()?;
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("could not read keys.json: {}", e))?;
    if text.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(&text).map_err(|e| {
        format!("keys.json is damaged ({}). Fix or delete data/keys.json - nothing was changed.", e)
    })
}

/// Keys saved for one provider (empty strings removed). Never fails.
pub fn load_keys(prefix: &str) -> Vec<String> {
    read_all()
        .ok()
        .and_then(|m| m.get(prefix).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|k| !k.trim().is_empty())
        .collect()
}

/// Add one key for a provider (ignored if it is already saved). Returns the new count.
pub fn add_key(prefix: &str, key: &str) -> Result<usize, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("empty key".to_string());
    }
    let mut all = read_all()?;
    let list = all.entry(prefix.to_string()).or_default();
    if !list.iter().any(|k| k == key) {
        list.push(key.to_string());
    }
    let count = list.len();
    let path = keys_path()?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let json = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| format!("could not write keys.json: {}", e))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("could not save keys.json: {}", e))?;
    Ok(count)
}

/// How many accounts each provider has (for the dashboard, /keys and check-keys).
pub fn status_report() -> Vec<(String, usize)> {
    let mut names: Vec<&str> = crate::research::PROVIDER_ORDER.to_vec();
    names.extend(["PIXABAY"]);
    names
        .into_iter()
        .map(|p| (p.to_string(), crate::research::collect_provider_keys(p).len()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_load_without_duplicates() {
        let p = "TESTPROVIDER";
        let before = load_keys(p).len();
        let n1 = add_key(p, "abc-123").unwrap();
        let n2 = add_key(p, "abc-123").unwrap();
        assert_eq!(n1, n2);
        assert!(load_keys(p).len() >= before.max(1));
        assert!(add_key(p, "  ").is_err());
    }
}
