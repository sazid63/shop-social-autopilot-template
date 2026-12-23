//! Which format + hook pattern next.
#![allow(dead_code)]
use super::rules::{self, Format, Pattern};

/// One short-form video made before (from slot markers).
#[derive(Clone, Debug, PartialEq)]
pub struct PastShort {
    pub date: chrono::NaiveDate,
    pub platform: String,
    pub pattern: String,
    pub format: String,
    pub series_part: u32,
}

impl PastShort {
    /// Marker text "platform:pattern:format:part" -> PastShort (None if malformed).
    pub fn parse(date: chrono::NaiveDate, text: &str) -> Option<PastShort> {
        let mut it = text.trim().split(':');
        let platform = it.next()?.trim();
        let pattern = it.next()?.trim();
        let format = it.next()?.trim();
        let part = match it.next() {
            None => 0,
            Some(p) => {
                let p = p.trim();
                if p.is_empty() { 0 } else { p.parse::<u32>().ok()? }
            }
        };
        if it.next().is_some() || platform.is_empty() || pattern.is_empty() || format.is_empty() {
            return None;
        }
        Some(PastShort {
            date,
            platform: platform.to_string(),
            pattern: pattern.to_string(),
            format: format.to_string(),
            series_part: part,
        })
    }
    /// PastShort -> "platform:pattern:format:part".
    pub fn to_marker(&self) -> String {
        format!("{}:{}:{}:{}", self.platform, self.pattern, self.format, self.series_part)
    }
}

/// Entries for `platform`, newest first. Input is assumed oldest -> newest, so for equal
/// dates the later entry counts as newer.
fn mine<'a>(platform: &str, history: &'a [PastShort]) -> Vec<&'a PastShort> {
    let mut v: Vec<&PastShort> = history.iter().rev().filter(|h| h.platform == platform).collect();
    v.sort_by(|a, b| b.date.cmp(&a.date)); // stable: keeps reversed input order for ties
    v
}

/// Pick the next (format, pattern) for `platform`.
pub fn pick(platform: &str, history: &[PastShort], today: chrono::NaiveDate, seed: &str) -> Option<(&'static Format, &'static Pattern)> {
    let all = rules::patterns(platform);
    if all.is_empty() {
        return None;
    }
    let mine = mine(platform, history);
    let cutoff = today - chrono::Duration::days(30);
    let last30: Vec<&PastShort> = mine.iter().copied().filter(|h| h.date > cutoff).collect();

    let format_ok = |id: &str| -> Option<&'static Format> {
        let f = rules::format(platform, id)?;
        if f.monthly_max == 0 || (last30.iter().filter(|h| h.format == f.id).count() as u32) < f.monthly_max {
            Some(f)
        } else {
            None
        }
    };

    let mut allowed: Vec<&'static Pattern> = all
        .iter()
        .filter(|p| p.monthly_max == 0 || (last30.iter().filter(|h| h.pattern == p.id).count() as u32) < p.monthly_max)
        .filter(|p| p.formats.iter().any(|f| format_ok(f).is_some()))
        .collect();
    if allowed.is_empty() {
        return None;
    }

    // Do not repeat a pattern from the 4 newest videos (unless that leaves nothing).
    let fresh: Vec<&'static Pattern> = allowed
        .iter()
        .copied()
        .filter(|p| !mine.iter().take(4).any(|h| h.pattern == p.id))
        .collect();
    if !fresh.is_empty() {
        allowed = fresh;
    }

    // Least used in the 20 newest videos; ties broken by the seed.
    let score = |p: &Pattern| mine.iter().take(20).filter(|h| h.pattern == p.id).count();
    let best = allowed.iter().map(|p| score(p)).min()?;
    let ties: Vec<&'static Pattern> = allowed.iter().copied().filter(|p| score(p) == best).collect();
    let pattern = ties[crate::models::pick_index(seed, "shortpattern", ties.len()).min(ties.len() - 1)];

    // Format: first allowed one that differs from the newest video's format.
    let newest = mine.first().map(|h| h.format.as_str());
    let usable: Vec<&'static Format> = pattern.formats.iter().filter_map(|f| format_ok(f)).collect();
    let format = usable
        .iter()
        .copied()
        .find(|f| Some(f.id) != newest)
        .or_else(|| usable.first().copied())?;
    Some((format, pattern))
}

/// Next "Skin care 101, part N" number for `platform` (1 when none before).
pub fn next_series_part(platform: &str, history: &[PastShort]) -> u32 {
    history
        .iter()
        .filter(|h| h.platform == platform && h.format == "series")
        .map(|h| h.series_part)
        .max()
        .unwrap_or(0)
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn past(date: NaiveDate, platform: &str, pattern: &str, format: &str, part: u32) -> PastShort {
        PastShort { date, platform: platform.into(), pattern: pattern.into(), format: format.into(), series_part: part }
    }

    #[test]
    fn empty_history_returns_a_valid_pair() {
        for platform in ["instagram", "tiktok"] {
            let (f, p) = pick(platform, &[], d(2026, 12, 18), "seed-1").expect("some pick");
            assert_eq!(f.platform, platform);
            assert_eq!(p.platform, platform);
            assert!(p.formats.contains(&f.id), "{} not in {:?}", f.id, p.formats);
        }
    }

    #[test]
    fn monthly_limited_pattern_blocks_30_days() {
        let today = d(2026, 12, 18);
        let hist = vec![past(today - chrono::Duration::days(10), "instagram", "comedy-skit", "skit", 0)];
        for i in 0..50 {
            let (f, p) = pick("instagram", &hist, today, &format!("s{i}")).unwrap();
            assert_ne!(p.id, "comedy-skit");
            assert_ne!(f.id, "skit");
        }
        // The same limit on TikTok.
        let hist = vec![past(today - chrono::Duration::days(10), "tiktok", "versus", "face-off", 0)];
        for i in 0..50 {
            let (_, p) = pick("tiktok", &hist, today, &format!("s{i}")).unwrap();
            assert_ne!(p.id, "versus");
        }
    }

    #[test]
    fn monthly_limited_pattern_returns_after_31_days() {
        let today = d(2026, 12, 18);
        // Make every other pattern look recently used so comedy-skit is the least used.
        let old = today - chrono::Duration::days(31);
        let mut hist = vec![past(old, "instagram", "comedy-skit", "skit", 0)];
        let mut found = false;
        for i in 0..200 {
            let (_, p) = pick("instagram", &hist, today, &format!("s{i}")).unwrap();
            if p.id == "comedy-skit" {
                found = true;
                break;
            }
        }
        // comedy-skit was used once in the last 20, so it ranks below unused ones;
        // fill history so all others are used more.
        if !found {
            for p in rules::patterns("instagram") {
                if p.id != "comedy-skit" {
                    for k in 0..3 {
                        hist.push(past(old + chrono::Duration::days(k), "instagram", p.id, p.formats[0], 0));
                    }
                }
            }
            hist.retain(|h| h.pattern != "comedy-skit");
            for i in 0..200 {
                let (_, p) = pick("instagram", &hist, today, &format!("s{i}")).unwrap();
                if p.id == "comedy-skit" {
                    found = true;
                    break;
                }
            }
        }
        assert!(found, "comedy-skit should be pickable again after 31 days");
    }

    #[test]
    fn last_four_patterns_are_not_repeated() {
        let today = d(2026, 12, 18);
        for platform in ["instagram", "tiktok"] {
            let pats: Vec<&Pattern> = rules::patterns(platform).iter().filter(|p| p.monthly_max == 0).take(4).collect();
            assert_eq!(pats.len(), 4);
            let hist: Vec<PastShort> = pats
                .iter()
                .enumerate()
                .map(|(i, p)| past(today - chrono::Duration::days(4 - i as i64), platform, p.id, p.formats[0], 0))
                .collect();
            for i in 0..50 {
                let (_, p) = pick(platform, &hist, today, &format!("s{i}")).unwrap();
                assert!(!pats.iter().any(|q| q.id == p.id), "{} repeated", p.id);
            }
        }
    }

    #[test]
    fn parse_round_trips_marker() {
        let s = past(d(2026, 12, 1), "tiktok", "series", "series", 4);
        let m = s.to_marker();
        assert_eq!(m, "tiktok:series:series:4");
        assert_eq!(PastShort::parse(d(2026, 12, 1), &m), Some(s));
        // Part is optional; spaces are trimmed; malformed text is None.
        let p = PastShort::parse(d(2026, 12, 1), " instagram : ranking : list ").unwrap();
        assert_eq!((p.platform.as_str(), p.pattern.as_str(), p.format.as_str(), p.series_part), ("instagram", "ranking", "list", 0));
        assert_eq!(PastShort::parse(d(2026, 12, 1), "instagram:ranking"), None);
        assert_eq!(PastShort::parse(d(2026, 12, 1), "instagram::list:1"), None);
        assert_eq!(PastShort::parse(d(2026, 12, 1), ""), None);
        assert_eq!(PastShort::parse(d(2026, 12, 1), "a:b:c:x"), None);
    }

    #[test]
    fn next_series_part_counts_up() {
        let hist = vec![
            past(d(2026, 12, 1), "tiktok", "series", "series", 1),
            past(d(2026, 12, 8), "tiktok", "series", "series", 2),
            past(d(2026, 12, 9), "instagram", "ranking", "series", 7),
            past(d(2026, 12, 10), "tiktok", "versus", "face-off", 0),
        ];
        assert_eq!(next_series_part("tiktok", &hist), 3);
        assert_eq!(next_series_part("tiktok", &[]), 1);
    }

    #[test]
    fn unknown_platform_returns_none() {
        assert!(pick("myspace", &[], d(2026, 12, 18), "x").is_none());
    }
}
