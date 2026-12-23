// ============================================================================
// logger.rs — logs to data/logs/app.log AND stderr.
//
// The release build hides the console window (windows_subsystem = "windows"),
// so eprintln! alone vanished. Everything important now lands in the log file.
// ============================================================================

use std::io::Write;
use std::sync::Mutex;

static LOG_LOCK: Mutex<()> = Mutex::new(());
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

fn log_path() -> Option<std::path::PathBuf> {
    let dir = crate::models::project_root().ok()?.join("data").join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("app.log"))
}

fn write_line(level: &str, msg: &str) {
    let line = format!(
        "{} [{}] {}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S"),
        level,
        msg
    );
    eprintln!("{}", line);
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(path) = log_path() {
        // Simple rotation: keep one previous file.
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > MAX_LOG_BYTES {
                let _ = std::fs::rename(&path, path.with_extension("log.old"));
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{}", line);
        }
    }
}

pub fn info(msg: &str) {
    write_line("INFO", msg);
}
pub fn warn(msg: &str) {
    write_line("WARN", msg);
}
pub fn error(msg: &str) {
    write_line("ERROR", msg);
}
