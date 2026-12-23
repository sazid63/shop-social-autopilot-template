//! One short status message for the owner every 6 hours (00:00, 06:00, 12:00, 18:00 UTC).
//! Everything else (problems, weekly stats) waits in storage `alerts/` and is folded in here.
//!   --cli digest [hours=6] [--telegram]   (without --telegram it only prints; queue is kept)

use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeMap;

fn shop_name(id: &str) -> &str {
    match id {
        "beauty" => "Beauty Shop",
        "parent" => "Parent Shop",
        other => other,
    }
}

fn nice_platform(p: &str) -> String {
    match p {
        "youtube" => "YouTube".into(),
        "facebook" => "Facebook".into(),
        "instagram" => "Instagram".into(),
        "bluesky" => "Bluesky".into(),
        "tiktok" => "TikTok".into(),
        "threads" => "Threads".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

fn esc(s: &str) -> String {
    crate::telegram::html_escape(s)
}

/// Shorten a raw error to something a person can read in one line.
pub fn plain(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.ends_with(':')).unwrap_or("");
    let t = first.trim_start_matches("- ").trim();
    let mut out: String = t.chars().take(90).collect();
    if t.chars().count() > 90 {
        out.push('…');
    }
    out
}

#[derive(Default, Debug, PartialEq)]
pub struct Window {
    pub posted: BTreeMap<String, Vec<String>>, // shop -> platforms posted
    pub failed: Vec<String>,                    // "Beauty Shop Facebook: why"
    pub late: BTreeMap<String, usize>,          // shop -> posts skipped as too late
}

/// Pure helper (tested): what happened to posts in the last `hours`.
pub fn window(records: &[Value], hours: i64, now: chrono::DateTime<chrono::Utc>) -> Window {
    let mut w = Window::default();
    for r in records {
        let g = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&g("updated_at")) else { continue };
        // window is (now - hours, now]; anything later belongs to the next message
        if at > now || now.signed_duration_since(at) > chrono::Duration::hours(hours) {
            continue;
        }
        let (shop, platform) = (g("shop"), g("platform"));
        match g("status").as_str() {
            "posted" if !g("post_id").starts_with("dry") => w.posted.entry(shop).or_default().push(nice_platform(&platform)),
            "failed" | "check-by-hand" => {
                w.failed.push(format!("{} {}: {}", shop_name(&shop), nice_platform(&platform), plain(&g("note"))))
            }
            "expired" => *w.late.entry(shop).or_default() += 1,
            _ => {}
        }
    }
    w
}

/// Pure helper (tested): group queued notes. Problems: (count, text). Reports: texts.
pub fn group_notes(notes: &[Value]) -> (Vec<(usize, String)>, Vec<String>) {
    let mut problems: Vec<(usize, String)> = Vec::new();
    let mut reports = Vec::new();
    for n in notes {
        let text = n.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if n.get("kind").and_then(|v| v.as_str()) == Some("report") {
            reports.push(text.to_string());
            continue;
        }
        // A bullet list (a header line, then "- a", "- b") counts as separate problems.
        let bullets: Vec<&str> = text.lines().map(str::trim).filter(|l| l.starts_with("- ")).collect();
        let items: Vec<String> = if bullets.is_empty() { vec![plain(text)] } else { bullets.iter().map(|b| plain(b)).collect() };
        for p in items.into_iter().filter(|p| !p.is_empty()) {
            match problems.iter_mut().find(|(_, t)| *t == p) {
                Some(x) => x.0 += 1,
                None => problems.push((1, p)),
            }
        }
    }
    (problems, reports)
}

/// Pure helper (tested): the weekly stats report boiled down to its per-platform lines.
pub fn short_report(report: &str) -> Vec<String> {
    report
        .lines()
        .filter(|l| l.starts_with("- ") && l.contains(" posts,"))
        .map(|l| {
            let l = l.trim_start_matches("- ").replace("beauty ", "Beauty Shop ").replace("parent ", "Parent Shop ");
            // "Beauty Shop youtube: 3 posts, 120 views, 40 likes, 2 comments" -> keep posts + views
            let mut parts = l.splitn(2, ": ");
            let who = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("");
            let keep: Vec<&str> = rest.split(", ").take(2).collect();
            format!("{}: {}", who, keep.join(", "))
        })
        .take(8)
        .collect()
}

pub struct Facts {
    pub when_utc: String,
    pub hours: i64,
    pub window: Window,
    pub queued: usize,
    pub problems: Vec<(usize, String)>,
    pub reports: Vec<String>,
    pub gh_failed: Vec<String>,
    pub storage_ok: bool,
}

/// Pure helper (tested): the message itself (Telegram HTML), short and easy to scan.
pub fn render(f: &Facts) -> String {
    let posted_total: usize = f.window.posted.values().map(|v| v.len()).sum();
    let trouble = !f.window.late.is_empty() || !f.window.failed.is_empty() || !f.problems.is_empty() || !f.gh_failed.is_empty() || !f.storage_ok;
    let (icon, mood) = if !f.storage_ok {
        ("🔴", "Storage not reachable")
    } else if trouble && posted_total == 0 {
        ("🔴", "Needs a look")
    } else if trouble {
        ("🟡", "Running, with problems")
    } else {
        ("🟢", "All good")
    };
    let mut m = format!("{} <b>{}</b>\n<i>{} · last {} h</i>\n", icon, mood, esc(&f.when_utc), f.hours);

    m.push_str("\n<b>Posted</b>\n");
    if posted_total == 0 {
        m.push_str("• nothing in this window\n");
    }
    for (shop, platforms) in &f.window.posted {
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for p in platforms {
            *count.entry(p.as_str()).or_default() += 1;
        }
        let list: Vec<String> = count.iter().map(|(p, n)| if *n > 1 { format!("{} ×{}", p, n) } else { p.to_string() }).collect();
        m.push_str(&format!("✅ {}: {}\n", esc(shop_name(shop)), esc(&list.join(", "))));
    }
    m.push_str(&format!("📦 {} waiting in the queue\n", f.queued));

    let mut issues: Vec<String> = Vec::new();
    if !f.window.late.is_empty() {
        let total: usize = f.window.late.values().sum();
        let by: Vec<String> = f.window.late.iter().map(|(s, n)| format!("{} {}", shop_name(s), n)).collect();
        issues.push(format!("⏭ {} posts skipped, too late ({})", total, esc(&by.join(", "))));
    }
    for x in f.window.failed.iter().take(4) {
        issues.push(format!("❌ {}", esc(x)));
    }
    if f.window.failed.len() > 4 {
        issues.push(format!("❌ …and {} more failed posts", f.window.failed.len() - 4));
    }
    for (n, t) in f.problems.iter().take(4) {
        let times = if *n > 1 { format!(" (×{})", n) } else { String::new() };
        issues.push(format!("⚠️ {}{}", esc(t), times));
    }
    for g in f.gh_failed.iter().take(3) {
        issues.push(format!("⚠️ GitHub run failed: {}", esc(g)));
    }
    if !f.storage_ok {
        issues.push("⚠️ Could not read storage (Hugging Face / B2)".into());
    }
    if !issues.is_empty() {
        m.push_str("\n<b>Needs a look</b>\n");
        for i in issues {
            m.push_str(&i);
            m.push('\n');
        }
    }

    for r in f.reports.iter().take(1) {
        let lines = short_report(r);
        if !lines.is_empty() {
            m.push_str("\n<b>This week</b>\n");
            for l in lines {
                m.push_str(&format!("📈 {}\n", esc(&l)));
            }
        }
    }
    m.trim_end().to_string()
}

fn utc_label(now: chrono::DateTime<chrono::Utc>) -> String {
    now.format("%-d %b, %-I:%M %p UTC").to_string()
}

async fn github_failures(client: &Client, hours: i64, end: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    let (Ok(token), Ok(repo)) = (std::env::var("GITHUB_TOKEN"), std::env::var("GITHUB_REPOSITORY")) else { return Vec::new() };
    let since = (end - chrono::Duration::hours(hours)).format("%Y-%m-%dT%H:%M:%SZ");
    let url = format!("https://api.github.com/repos/{}/actions/runs?status=failure&per_page=20&created=%3E{}", repo, since);
    let Ok(r) = client.get(url).bearer_auth(token).header("User-Agent", "sma-digest").send().await else { return Vec::new() };
    let v: Value = r.json().await.unwrap_or(Value::Null);
    let mut names: Vec<String> = Vec::new();
    for run in v["workflow_runs"].as_array().cloned().unwrap_or_default() {
        let n = run["name"].as_str().unwrap_or("workflow").to_string();
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

/// Pure helper (tested): a schedule file can still post only if its day is today or yesterday
/// (UTC); older files are past the 6-hour limit and are just leftovers.
pub fn still_due(key: &str, today: chrono::NaiveDate) -> bool {
    key.split('/')
        .nth(2)
        .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        .map(|d| d >= today - chrono::Duration::days(1))
        .unwrap_or(true)
}

/// Pure helper (tested): the latest slot boundary (multiple of `hours` UTC) at or before `now`.
pub fn slot_end(now: chrono::DateTime<chrono::Utc>, hours: i64) -> chrono::DateTime<chrono::Utc> {
    let step = hours.max(1) * 3600;
    let t = now.timestamp();
    chrono::DateTime::from_timestamp(t - t.rem_euclid(step), 0).unwrap_or(now)
}

/// Build the digest; with `send`, post it to Telegram and clear the queued notes it covered.
pub async fn run(client: &Client, hours: i64, send: bool) -> Result<String, String> {
    let now = chrono::Utc::now();
    // A sent message covers whole slots (e.g. 00:00-06:00 UTC) even if the run starts late,
    // so nothing falls between two messages and nothing is counted twice.
    let end = if send { slot_end(now, hours) } else { now };
    let b2 = crate::hosting::B2::from_env();
    let mut storage_ok = b2.is_some();
    let records = match crate::performance::load_posted(client, 1500).await {
        Ok((r, _, _)) => r,
        Err(_) => {
            storage_ok = false;
            Vec::new()
        }
    };
    let (mut queued, mut notes, mut note_keys) = (0, Vec::new(), Vec::new());
    if let Some(b2) = &b2 {
        match crate::hosting::b2_list(client, b2, "schedule/").await {
            Ok(keys) => {
                let done: std::collections::BTreeSet<String> = records
                    .iter()
                    .filter_map(|r| r.get("job_id").and_then(|v| v.as_str()).map(String::from))
                    .collect();
                queued = keys
                    .iter()
                    .filter(|k| k.ends_with(".json"))
                    .filter(|k| still_due(k, now.date_naive()))
                    .filter(|k| !done.contains(k.rsplit('/').next().unwrap_or("").trim_end_matches(".json")))
                    .count();
            }
            Err(_) => storage_ok = false,
        }
        if let Ok(keys) = crate::hosting::b2_list(client, b2, "alerts/").await {
            for k in keys.iter().filter(|k| k.ends_with(".json")) {
                if let Ok(bytes) = crate::hosting::b2_get(client, b2, k).await {
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        notes.push(v);
                    }
                }
                note_keys.push(k.clone());
            }
        }
    }
    let (problems, reports) = group_notes(&notes);
    let facts = Facts {
        when_utc: utc_label(now),
        hours,
        window: window(&records, hours, end),
        queued,
        problems,
        reports,
        gh_failed: github_failures(client, hours, end).await,
        storage_ok,
    };
    let text = render(&facts);
    if send {
        crate::telegram::send_owner_html(client, &text).await?;
        if let Some(b2) = &b2 {
            for k in &note_keys {
                let _ = crate::hosting::b2_delete(client, b2, k).await;
            }
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_short_and_clear() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-03T12:00:00+00:00").unwrap().with_timezone(&chrono::Utc);
        let recs: Vec<Value> = serde_json::from_str(
            r#"[{"shop":"beauty","platform":"youtube","status":"posted","post_id":"a","updated_at":"2026-12-03T10:00:00+00:00"},
                {"shop":"beauty","platform":"youtube","status":"posted","post_id":"b","updated_at":"2026-12-03T11:00:00+00:00"},
                {"shop":"parent","platform":"facebook","status":"failed","post_id":"","note":"Graph 190: token expired\nmore","updated_at":"2026-12-03T09:00:00+00:00"},
                {"shop":"parent","platform":"youtube","status":"posted","post_id":"old","updated_at":"2026-12-02T01:00:00+00:00"},
                {"shop":"parent","platform":"bluesky","status":"expired","updated_at":"2026-12-03T08:00:00+00:00"}]"#,
        )
        .unwrap();
        let w = window(&recs, 6, now);
        assert_eq!(w.posted.get("beauty").map(|v| v.len()), Some(2));
        assert!(w.posted.get("parent").is_none());
        assert_eq!(w.failed, vec!["Parent Shop Facebook: Graph 190: token expired".to_string()]);
        assert_eq!(w.late.get("parent"), Some(&1));
        let notes: Vec<Value> = serde_json::from_str(
            r#"[{"kind":"problem","text":"Bing down"},{"kind":"problem","text":"Bing down"},{"kind":"report","text":"Our posts:\n- beauty youtube: 3 posts, 120 views, 4 likes, 0 comments\n"}]"#,
        )
        .unwrap();
        let (p, r) = group_notes(&notes);
        assert_eq!(p, vec![(2, "Bing down".to_string())]);
        let f = Facts { when_utc: utc_label(now), hours: 6, window: w, queued: 5, problems: p, reports: r, gh_failed: vec![], storage_ok: true };
        let m = render(&f);
        assert!(m.starts_with("🟡 <b>Running, with problems</b>"));
        assert!(m.contains("3 Dec, 12:00 PM UTC"));
        assert!(m.contains("✅ Beauty Shop: YouTube ×2"));
        assert!(m.contains("⚠️ Bing down (×2)"));
        assert!(m.contains("📈 Beauty Shop youtube: 3 posts, 120 views"));
        assert!(m.len() < 900);
        let late = chrono::DateTime::parse_from_rfc3339("2026-12-03T06:20:00+00:00").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(slot_end(late, 6).to_rfc3339(), "2026-12-03T06:00:00+00:00");
        let t = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert!(still_due("schedule/beauty/2026-12-02/a.json", t));
        assert!(still_due("schedule/beauty/2026-12-03/a.json", t));
        assert!(!still_due("schedule/parent/2026-11-30/a.json", t));
        let quiet = Facts { when_utc: "x".into(), hours: 6, window: Window::default(), queued: 0, problems: vec![], reports: vec![], gh_failed: vec![], storage_ok: true };
        assert!(render(&quiet).starts_with("🟢 <b>All good</b>"));
        assert_eq!(plain("Posting problem(s):\n- beauty x: y"), "beauty x: y");
    }
}
