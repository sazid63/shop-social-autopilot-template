// ============================================================================
// store.rs — safe JSON storage (one file per record type, update-by-id)
//
// Replaces the old "one file per day, append on every save" design which:
//   * duplicated every record each time a status changed,
//   * lost jobs scheduled for a future day (they were stored in today's file),
//   * overwrote the file with an empty list if it ever failed to parse.
//
// Rules here:
//   * every write is atomic (write temp file, then rename),
//   * records are updated by id (upsert), never appended blindly,
//   * a corrupt file is moved aside (.corrupt-<time>) instead of overwritten.
// ============================================================================

use serde::{de::DeserializeOwned, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

/// One process-wide lock so the scheduler thread, dashboard commands and the
/// Telegram bot never read/write the same file at the same moment.
static IO_LOCK: Mutex<()> = Mutex::new(());

fn store_dir() -> std::io::Result<PathBuf> {
    let dir = crate::models::project_root()?.join("data").join("store");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn path_for(name: &str) -> std::io::Result<PathBuf> {
    Ok(store_dir()?.join(format!("{}.json", name)))
}

fn read_list<T: DeserializeOwned>(path: &PathBuf) -> std::io::Result<Vec<T>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<Vec<T>>(&text) {
        Ok(v) => Ok(v),
        Err(e) => {
            // Never silently throw data away: keep the broken file for inspection.
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
            let aside = path.with_extension(format!("corrupt-{}", stamp));
            let _ = fs::rename(path, &aside);
            crate::logger::error(&format!(
                "store: {:?} was unreadable ({}). Moved to {:?}; starting empty.",
                path, e, aside
            ));
            Ok(Vec::new())
        }
    }
}

fn write_list<T: Serialize>(path: &PathBuf, items: &[T]) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(items)?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Load every record in `name`.
pub fn load_all<T: DeserializeOwned>(name: &str) -> std::io::Result<Vec<T>> {
    let _g = IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    read_list(&path_for(name)?)
}

/// Read a preview without creating or repairing the data file. Malformed JSON is an error.
pub fn load_all_read_only<T: DeserializeOwned>(name: &str) -> std::io::Result<Vec<T>> {
    let _g = IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = crate::models::project_root()?.join("data").join("store").join(format!("{}.json", name));
    match fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => Ok(Vec::new()),
        Ok(text) => serde_json::from_str(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Insert new records, or replace existing ones with the same id.
pub fn upsert<T, F>(name: &str, items: &[T], id_of: F) -> std::io::Result<()>
where
    T: Serialize + DeserializeOwned + Clone,
    F: Fn(&T) -> String,
{
    if items.is_empty() {
        return Ok(());
    }
    let _g = IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = path_for(name)?;
    let mut all: Vec<T> = read_list(&path)?;
    for item in items {
        let id = id_of(item);
        if let Some(slot) = all.iter_mut().find(|x| id_of(x) == id) {
            *slot = item.clone();
        } else {
            all.push(item.clone());
        }
    }
    write_list(&path, &all)
}

/// Keep only the records for which `keep` is true (used to forget old history so
/// the files never grow without limit). Returns how many were removed.
pub fn retain<T, F>(name: &str, keep: F) -> std::io::Result<usize>
where
    T: Serialize + DeserializeOwned,
    F: Fn(&T) -> bool,
{
    let _g = IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = path_for(name)?;
    let all: Vec<T> = read_list(&path)?;
    let before = all.len();
    let kept: Vec<T> = all.into_iter().filter(|x| keep(x)).collect();
    if kept.len() != before {
        write_list(&path, &kept)?;
    }
    Ok(before - kept.len())
}

/// True when an RFC3339 timestamp is more than `days` days old (unreadable = not old).
pub fn older_than_days(rfc3339: &str, days: i64) -> bool {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .map(|t| chrono::Utc::now().signed_duration_since(t.with_timezone(&chrono::Utc)) > chrono::Duration::days(days))
        .unwrap_or(false)
}

/// Today's date (UTC) as YYYY-MM-DD — the single definition of "today".
pub fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

/// True when an RFC3339 timestamp falls on today's UTC date.
pub fn is_today(rfc3339: &str) -> bool {
    rfc3339.starts_with(&today())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
    struct Item {
        id: String,
        n: i32,
    }

    fn item(id: &str, n: i32) -> Item {
        Item { id: id.into(), n }
    }

    fn unique(prefix: &str) -> String {
        format!("test_{}_{}", prefix, uuid::Uuid::new_v4())
    }

    fn cleanup(name: &str) {
        if let Ok(p) = path_for(name) {
            let _ = fs::remove_file(p);
        }
    }

    #[test]
    fn upsert_inserts_then_replaces_by_id() {
        let name = unique("upsert");
        upsert(&name, &[item("a", 1)], |i| i.id.clone()).unwrap();
        upsert(&name, &[item("a", 2), item("b", 3)], |i| i.id.clone()).unwrap();
        let all: Vec<Item> = load_all(&name).unwrap();
        assert_eq!(all, vec![item("a", 2), item("b", 3)]);
        cleanup(&name);
    }

    #[test]
    fn retain_removes_and_counts() {
        let name = unique("retain");
        upsert(&name, &[item("a", 1), item("b", 2)], |i| i.id.clone()).unwrap();
        let removed = retain::<Item, _>(&name, |i| i.n > 1).unwrap();
        assert_eq!(removed, 1);
        let all: Vec<Item> = load_all(&name).unwrap();
        assert_eq!(all, vec![item("b", 2)]);
        cleanup(&name);
    }

    #[test]
    fn missing_file_loads_empty() {
        let name = unique("missing");
        let all: Vec<Item> = load_all(&name).unwrap();
        assert!(all.is_empty());
    }

    #[test]
    fn corrupt_file_is_moved_aside_not_overwritten() {
        let name = unique("corrupt");
        let path = path_for(&name).unwrap();
        fs::write(&path, "{ not json").unwrap();
        let all: Vec<Item> = load_all(&name).unwrap();
        assert!(all.is_empty());
        assert!(!path.exists(), "broken file should have been renamed");
        let dir = path.parent().unwrap().to_path_buf();
        for e in fs::read_dir(dir).unwrap().flatten() {
            if e.file_name().to_string_lossy().starts_with(&name) {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    #[test]
    fn older_than_days_handles_old_new_and_garbage() {
        let old = (chrono::Utc::now() - chrono::Duration::days(5)).to_rfc3339();
        let new = chrono::Utc::now().to_rfc3339();
        assert!(older_than_days(&old, 3));
        assert!(!older_than_days(&new, 3));
        assert!(!older_than_days("garbage", 3));
    }

    #[test]
    fn today_matches_is_today() {
        assert!(is_today(&chrono::Utc::now().to_rfc3339()));
        assert!(!is_today("2000-01-01T00:00:00+00:00"));
    }
}
