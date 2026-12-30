//! Provider rate-limit marks keyed by harness/model pair.
//!
//! When an attempt fails with provider text that names a reset time
//! (`watchdog::FailureInfo::retry_after`), the pair is marked "limited until"
//! that Unix second. Every node sharing the pair — across runs and Crew
//! members — then carries `rate_limited_until` in its compact UI frame, so
//! the console can badge cards before they burn another attempt. Marks are
//! in-memory and process-local: a restart simply re-learns them from the
//! next provider error, and an expired mark stops matching on its own.

use std::collections::BTreeMap;
use std::sync::Mutex;

static LIMITS: Mutex<BTreeMap<(String, Option<String>), u64>> = Mutex::new(BTreeMap::new());

/// Record `until` (Unix seconds) for the pair, keeping the latest mark seen
/// and dropping entries whose time has already passed.
pub fn note(harness: &str, model: Option<&str>, until: u64, now: u64) {
    if until <= now {
        return;
    }
    let mut limits = LIMITS.lock().unwrap();
    limits.retain(|_, ts| *ts > now);
    let key = (harness.to_string(), model.map(str::to_string));
    limits
        .entry(key)
        .and_modify(|ts| *ts = (*ts).max(until))
        .or_insert(until);
}

/// The active mark for the pair, if any. `until` is strictly in the future.
pub fn active_for(harness: &str, model: Option<&str>, now: u64) -> Option<u64> {
    LIMITS
        .lock()
        .unwrap()
        .get(&(harness.to_string(), model.map(str::to_string)))
        .copied()
        .filter(|until| *until > now)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Convenience for call sites holding a classified failure: only failures
/// whose provider text exposed a reset time mark the pair.
pub fn note_failure(harness: &str, model: Option<&str>, failure: &crate::watchdog::FailureInfo) {
    if let Some(until) = failure.retry_after {
        note(harness, model, until, now_secs());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_keep_the_latest_and_expire_on_time() {
        note("lim-a", None, 1_000, 500);
        assert_eq!(active_for("lim-a", None, 500), Some(1_000));
        assert_eq!(active_for("lim-a", None, 999), Some(1_000));
        assert_eq!(active_for("lim-a", None, 1_000), None, "until is exclusive");
        assert_eq!(
            active_for("lim-a", Some("m"), 500),
            None,
            "model must match"
        );
        assert_eq!(active_for("other", None, 500), None, "harness must match");

        note("lim-a", None, 2_000, 600);
        assert_eq!(active_for("lim-a", None, 600), Some(2_000), "latest wins");
        note("lim-a", None, 1_500, 700);
        assert_eq!(
            active_for("lim-a", None, 700),
            Some(2_000),
            "an older mark never shortens the window"
        );

        note("lim-b", Some("m1"), 900, 800);
        assert_eq!(active_for("lim-b", Some("m1"), 800), Some(900));
        assert_eq!(active_for("lim-b", None, 800), None);

        note("lim-c", None, 100, 200);
        assert_eq!(active_for("lim-c", None, 200), None, "past marks ignored");
    }

    #[test]
    fn note_failure_only_marks_provider_reset_times() {
        let failure = crate::watchdog::FailureInfo {
            class: crate::watchdog::FailureClass::ProviderQuota,
            summary: "usage limit".into(),
            retry_after: Some(4_000_000_000),
            harness: "lim-d".into(),
            model: None,
        };
        note_failure("lim-d", None, &failure);
        assert!(active_for("lim-d", None, now_secs()).is_some());

        let no_reset = crate::watchdog::FailureInfo {
            retry_after: None,
            ..failure.clone()
        };
        note_failure("lim-e", None, &no_reset);
        assert_eq!(active_for("lim-e", None, now_secs()), None);
    }
}
