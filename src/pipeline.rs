// ============================================================================
// pipeline.rs — the ONE place that knows how to run / pause / cycle the pipeline.
//
// Before, the dashboard button, the Telegram bot and the scheduler each had
// their own copy of "run a full cycle" and their own "online" flag, and they
// disagreed (Telegram /pause changed a flag the scheduler never looked at).
// ============================================================================

use crate::PipelineState;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Only ONE heavy job (research, ffmpeg, scheduling) runs at a time.
pub static WORK_LOCK: Mutex<()> = Mutex::new(());
/// Posting has its own lock, so a long video render never delays a due post.
pub static PUBLISH_LOCK: Mutex<()> = Mutex::new(());

static QUEUE_SEQ: AtomicU64 = AtomicU64::new(1);
const QUEUE_KEEP: usize = 50;

/// Add a line to the dashboard activity list. Ids always increase, never repeat.
pub fn push_queue(state: &PipelineState, label: &str, meta: &str, status: &str) {
    let id = QUEUE_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut inner) = state.inner.lock() {
        inner.queue.push(crate::QueueItem {
            id: format!("q-{:05}", id),
            label: label.to_string(),
            status: status.to_string(),
            meta: meta.to_string(),
        });
        let len = inner.queue.len();
        if len > QUEUE_KEEP {
            inner.queue.drain(0..len - QUEUE_KEEP);
        }
    }
}

/// Start or pause the automatic scheduler. `scheduler.running` is the single
/// source of truth; `AppState.online` is only a mirror for the dashboard.
pub fn set_running(state: &PipelineState, running: bool) {
    if let Ok(mut ss) = state.scheduler.lock() {
        ss.running = running;
    }
    if let Ok(mut inner) = state.inner.lock() {
        inner.online = running;
    }
    crate::logger::info(if running { "pipeline: STARTED" } else { "pipeline: PAUSED" });
}

/// Research -> videos -> schedule, once, right now. Used by the dashboard
/// "Full Cycle" button and Telegram /run-now. Never call from async code
/// directly (use runtime::spawn_blocking).
pub fn run_full_cycle(state: &PipelineState) -> Result<serde_json::Value, String> {
    let _busy = WORK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut notes: Vec<String> = Vec::new();

    let research = crate::research::research_daily_inner(state);
    let new_concepts = match &research {
        Ok(c) => c.len(),
        Err(e) => {
            notes.push(format!("research: {}", e));
            0
        }
    };

    // Videos can still be made from concepts that already exist today.
    let videos = crate::video::generate_videos_daily_inner(state);
    let videos_made = match &videos {
        Ok(v) => v.iter().filter(|j| j.status == "complete").count(),
        Err(e) => {
            notes.push(format!("video: {}", e));
            0
        }
    };

    let scheduled = crate::publish::schedule_today_inner(state);
    let posts_scheduled = match &scheduled {
        Ok(p) => p.len(),
        Err(e) => {
            notes.push(format!("schedule: {}", e));
            0
        }
    };

    push_queue(
        state,
        &format!("Full cycle: {} concepts, {} videos, {} posts", new_concepts, videos_made, posts_scheduled),
        "manual",
        if notes.is_empty() { "complete" } else { "failed" },
    );
    crate::logger::info(&format!(
        "full cycle: concepts={} videos={} scheduled={} problems={:?}",
        new_concepts, videos_made, posts_scheduled, notes
    ));

    Ok(serde_json::json!({
        "research_done": new_concepts,
        "videos_created": videos_made,
        "posts_scheduled": posts_scheduled,
        "problems": notes,
        "success": notes.is_empty(),
    }))
}
