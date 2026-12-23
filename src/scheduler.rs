// ============================================================================
// scheduler.rs — the automatic engine.
//
// A background thread calls `handle_tick` once per second. Each stage
// (research, video, schedule, publish) has its own timer based on the REAL
// clock (unix seconds), so:
//   * nothing stalls after midnight (the old per-day tick counter did),
//   * a failing stage backs off (30s, 60s, 120s ... up to 30 min) instead of
//     retrying every few seconds and flooding the activity list,
//   * only one heavy job runs at a time (WORK_LOCK).
// ============================================================================

use crate::pipeline::{push_queue, PUBLISH_LOCK, WORK_LOCK};
use crate::PipelineState;

/// How often the "is there work to do?" checks run (they read small files).
const CHECK_EVERY_SECS: i64 = 10;
/// Minimum seconds between two SUCCESSFUL runs of a stage.
const GAP_RESEARCH: i64 = 120;
const GAP_VIDEO: i64 = 30;
const GAP_SCHEDULE: i64 = 60;
const GAP_PUBLISH: i64 = 20;
const BACKOFF_BASE: i64 = 30;
const BACKOFF_MAX: i64 = 1800;
const HEARTBEAT_SECS: i64 = 600;

/// Timing of one stage.
#[derive(Default, Clone, Debug)]
pub struct Stage {
    /// Last time it ran OK (unix seconds, 0 = never).
    pub last_ok: i64,
    /// Do not try again before this time.
    pub retry_at: i64,
    /// Failures in a row (drives the back-off).
    pub fails: u32,
    pub last_error: Option<String>,
}

impl Stage {
    pub fn due(&self, now: i64) -> bool {
        now >= self.retry_at
    }
    pub fn ok(&mut self, now: i64, gap: i64) {
        self.last_ok = now;
        self.retry_at = now + gap;
        self.fails = 0;
        self.last_error = None;
    }
    pub fn fail(&mut self, now: i64, err: &str) {
        self.fails += 1;
        let wait = (BACKOFF_BASE << (self.fails - 1).min(6)).min(BACKOFF_MAX);
        self.retry_at = now + wait;
        self.last_error = Some(err.to_string());
    }
}

#[derive(Default, Clone)]
pub struct SchedulerState {
    pub running: bool,
    pub total_ticks: u64,
    pub last_check: i64,
    pub last_heartbeat: i64,
    pub research: Stage,
    pub video: Stage,
    pub schedule: Stage,
    pub publish: Stage,
}

impl SchedulerState {
    pub fn new() -> Self {
        Self::default()
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Called once per second by the heartbeat thread.
pub fn handle_tick(state: &PipelineState) {
    let now = now_secs();
    {
        let mut ss = match state.scheduler.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if !ss.running {
            return;
        }
        ss.total_ticks += 1;
        if now - ss.last_check < CHECK_EVERY_SECS {
            return;
        }
    }

    // If something heavy (a manual Full Cycle, a video render) is running, wait.
    // last_check is only moved AFTER the lock is ours, so a busy lock costs one
    // second, not a whole check interval.
    let _busy = match WORK_LOCK.try_lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if let Ok(mut ss) = state.scheduler.lock() {
        ss.last_check = now;
    }

    heartbeat(state, now);

    // The cloud is the conductor now (worker + GitHub); these old PC timers stay off.
    // The app's own timers stay off so the two never do the same job twice.
    if !crate::publish::local_posting_on() {
        return;
    }

    // ---- Research ----
    if stage_due(state, now, |s| &s.research) && needs_research() {
        run_stage(state, now, "Research", GAP_RESEARCH, |s| &mut s.research, |st| {
            crate::research::research_daily_inner(st).map(|c| format!("{} new concept(s)", c.len()))
        });
    }
    // ---- Video ----
    if stage_due(state, now, |s| &s.video) && crate::video::video_work_pending() {
        run_stage(state, now, "Video", GAP_VIDEO, |s| &mut s.video, |st| {
            crate::video::generate_videos_daily_inner(st).map(|j| {
                format!("{} video(s) made", j.iter().filter(|x| x.status == "complete").count())
            })
        });
    }
    // ---- Schedule ----
    if stage_due(state, now, |s| &s.schedule) && crate::publish::scheduling_needed() {
        run_stage(state, now, "Schedule", GAP_SCHEDULE, |s| &mut s.schedule, |st| {
            crate::publish::schedule_today_inner(st).map(|j| format!("{} post(s) queued", j.len()))
        });
    }
}

/// Called once per second by its OWN thread. Posting is light and time-critical,
/// so it must never wait for a long video render (which holds WORK_LOCK).
pub fn handle_publish_tick(state: &PipelineState) {
    static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = now_secs();
    {
        let running = state.scheduler.lock().map(|s| s.running).unwrap_or(false);
        if !running || now - LAST.load(std::sync::atomic::Ordering::Relaxed) < CHECK_EVERY_SECS {
            return;
        }
    }
    let _busy = match PUBLISH_LOCK.try_lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    LAST.store(now, std::sync::atomic::Ordering::Relaxed);
    crate::publish::store_cleanup_if_due();

    // The cloud posts. Never post from here too, or a post could go out twice.
    if !crate::publish::local_posting_on() {
        return;
    }

    if stage_due(state, now, |s| &s.publish) && crate::publish::publish_needed() {
        run_stage(state, now, "Publish", GAP_PUBLISH, |s| &mut s.publish, |st| {
            crate::publish::publish_due_inner(st).map(|j| {
                let done = j.iter().filter(|x| x.status == "posted" || x.status == "manual").count();
                format!("{} post(s) delivered", done)
            })
        });
    }
}

fn stage_due(state: &PipelineState, now: i64, pick: impl Fn(&SchedulerState) -> &Stage) -> bool {
    match state.scheduler.lock() {
        Ok(ss) => pick(&ss).due(now),
        Err(p) => pick(&p.into_inner()).due(now),
    }
}

/// Run one stage, record the result in the activity list, log, and update timers.
fn run_stage(
    state: &PipelineState,
    now: i64,
    name: &str,
    gap: i64,
    pick: impl Fn(&mut SchedulerState) -> &mut Stage,
    work: impl FnOnce(&PipelineState) -> Result<String, String>,
) {
    let result = work(state);
    let finished = now_secs();
    let mut ss = match state.scheduler.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let stage = pick(&mut ss);
    match result {
        Ok(msg) => {
            stage.ok(finished, gap);
            drop(ss);
            push_queue(state, &format!("{}: {}", name, msg), "auto", "complete");
            crate::logger::info(&format!("scheduler: {} ok - {}", name, msg));
        }
        Err(e) => {
            stage.fail(finished, &e);
            let wait = stage.retry_at - finished;
            drop(ss);
            push_queue(state, &format!("{} FAILED (retry in {}s)", name, wait), &e, "failed");
            crate::logger::error(&format!("scheduler: {} failed - {} (retry in {}s)", name, e, wait));
        }
    }
    let _ = now;
}

fn heartbeat(state: &PipelineState, now: i64) {
    let mut ss = match state.scheduler.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if now - ss.last_heartbeat < HEARTBEAT_SECS {
        return;
    }
    ss.last_heartbeat = now;
    drop(ss);
    crate::logger::info(&format!(
        "scheduler: alive - concepts={} videos={} open_posts={}",
        crate::models::concept_count_today().unwrap_or(0),
        crate::models::ready_video_count_today().unwrap_or(0),
        crate::models::load_open_publish_jobs().map(|j| j.len()).unwrap_or(0),
    ));
}

/// Research is needed until each shop has its 2 concepts for today.
pub fn needs_research() -> bool {
    let concepts = crate::models::load_concepts_for_today().unwrap_or_default();
    crate::models::active_shops()
        .iter()
        .any(|shop| concepts.iter().filter(|c| c.shop == shop.id).count() < crate::models::videos_per_shop() as usize)
}

/// For the dashboard: stage timings as JSON.
pub fn status_json(state: &PipelineState) -> serde_json::Value {
    let ss = match state.scheduler.lock() {
        Ok(g) => g.clone(),
        Err(p) => p.into_inner().clone(),
    };
    let stage = |s: &Stage| {
        serde_json::json!({
            "last_ok": s.last_ok,
            "retry_at": s.retry_at,
            "fails": s.fails,
            "last_error": s.last_error,
        })
    };
    serde_json::json!({
        "running": ss.running,
        "total_ticks": ss.total_ticks,
        "now": now_secs(),
        "research": stage(&ss.research),
        "video": stage(&ss.video),
        "schedule": stage(&ss.schedule),
        "publish": stage(&ss.publish),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_then_caps() {
        let mut s = Stage::default();
        s.fail(1000, "x");
        assert_eq!(s.retry_at, 1030);
        s.fail(1030, "x");
        assert_eq!(s.retry_at, 1030 + 60);
        for _ in 0..20 {
            s.fail(2000, "x");
        }
        assert_eq!(s.retry_at, 2000 + BACKOFF_MAX);
    }

    #[test]
    fn success_clears_failures() {
        let mut s = Stage::default();
        s.fail(10, "boom");
        s.ok(100, 60);
        assert_eq!(s.fails, 0);
        assert!(s.last_error.is_none());
        assert!(!s.due(120));
        assert!(s.due(160));
    }

    #[test]
    fn works_across_midnight() {
        // Old design compared per-day tick counters and stalled after midnight.
        // With wall-clock seconds, a stage that ran at 23:59:50 is due again soon after.
        let mut s = Stage::default();
        let before_midnight = 1_700_000_000 - 10;
        s.ok(before_midnight, 60);
        assert!(s.due(before_midnight + 60));
    }
}
