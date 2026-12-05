//! Opening the window after a week away. Someone who hasn't had Kiri's
//! window on screen for 7 days or more is on an old version, and tends to
//! pass over the corner card that offers a newer one. For them the
//! automatic check says how many days they were away (`"away"` on its
//! update event), and the page downloads the release by itself and opens
//! on an "update first" screen; the restart still waits for a press. The
//! Mac (ui/mod.rs) and Windows (kiri-win's update.rs, which includes this
//! file) use it the same way. Linux's window comes from a package and never
//! updates itself, so it never asks.
//!
//! `lastSeen` in ui.json is when the window was last on screen, in
//! milliseconds since the epoch, written by the app (never by the page)
//! when the window comes on screen and at each automatic check while it
//! is. Coming on screen writes over the value the check that follows needs,
//! so the value from before is kept here for that check ([`shown`], [`since`]).

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// How long without the window on screen counts as away.
pub const AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long after the window came on screen the check that follows still
/// counts from the `lastSeen` before it: more than the page takes to load
/// and ask, and than the re-check takes to notice a wake (recheck.rs).
const GRACE: Duration = Duration::from_secs(15 * 60);
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// The `lastSeen` saved before the window last came on screen, and when it did.
static SHOWN: Mutex<Option<(Option<u64>, u64)>> = Mutex::new(None);

/// Whole days away, when that is [`AFTER`] or more. `None` when there is
/// no record, when the clock went backwards, or when it is sooner.
pub fn days(last_seen_ms: Option<u64>, now_ms: u64) -> Option<u64> {
    let away = now_ms.checked_sub(last_seen_ms?)?;
    (away >= AFTER.as_millis() as u64).then_some(away / DAY_MS)
}

/// The window came on screen at `now_ms`, and `before` is the `lastSeen`
/// about to be written over: kept for the check that follows. Whether the
/// person was away.
pub fn shown(before: Option<u64>, now_ms: u64) -> bool {
    *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = Some((before, now_ms));
    days(before, now_ms).is_some()
}

/// The `lastSeen` an automatic check counts from: the one saved, unless the
/// window came on screen just before it, which wrote over it; then the one
/// from before that. A showing counts for one check.
pub fn since(saved: Option<u64>, now_ms: u64) -> Option<u64> {
    let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner).take();
    pick(saved, shown, now_ms)
}

fn pick(saved: Option<u64>, shown: Option<(Option<u64>, u64)>, now_ms: u64) -> Option<u64> {
    match shown {
        Some((before, at)) if now_ms.checked_sub(at).is_some_and(|d| d <= GRACE.as_millis() as u64) => before,
        _ => saved,
    }
}

/// Whether ui.json holds nothing the person saved in the window: only
/// `lastSeen`, which the app writes each time the window comes on screen,
/// and `updateAway`, which `kiri update --when-away` can save before the
/// window ever opened. Until something else is saved, the next start is
/// still the first one (the language step), as it was when no file existed.
pub fn untouched(saved: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(saved).ok().and_then(|v| v.as_object().map(|o| o.keys().all(|k| k == "updateAway" || k == "lastSeen"))).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000_000;

    #[test]
    fn away_from_seven_days_in_whole_days() {
        let week = AFTER.as_millis() as u64;
        assert_eq!(days(Some(T), T + week), Some(7), "exactly a week");
        assert_eq!(days(Some(T), T + week - 1), None, "a millisecond short of a week");
        assert_eq!(days(Some(T), T + week + DAY_MS - 1), Some(7));
        assert_eq!(days(Some(T), T + 30 * DAY_MS + 5), Some(30));
        assert_eq!(days(Some(T), T + 2 * DAY_MS), None, "two days is not away");
        assert_eq!(days(Some(T), T), None);
    }

    #[test]
    fn no_record_or_a_clock_set_back_is_not_away() {
        assert_eq!(days(None, T), None, "never seen: a first start, or a Kiri from before lastSeen");
        assert_eq!(days(Some(T + 60_000), T), None, "the clock went back");
        assert_eq!(days(Some(T + 30 * DAY_MS), T), None);
    }

    #[test]
    fn the_check_after_a_showing_counts_from_before_it() {
        let old = Some(T - 9 * DAY_MS);
        // The window came on screen and wrote lastSeen = T; the page's
        // check a moment later still sees the nine days.
        assert_eq!(pick(Some(T), Some((old, T)), T + 2_000), old);
        assert_eq!(days(pick(Some(T), Some((old, T)), T + 2_000), T + 2_000), Some(9));
        // Up to GRACE after it, not later: a re-check hours later counts from the save.
        let grace = GRACE.as_millis() as u64;
        assert_eq!(pick(Some(T), Some((old, T)), T + grace), old);
        assert_eq!(pick(Some(T), Some((old, T)), T + grace + 1), Some(T));
        // A clock set back since the showing: the save.
        assert_eq!(pick(Some(T), Some((old, T)), T - 1), Some(T));
        // Never seen before that showing: not away.
        assert_eq!(pick(Some(T), Some((None, T)), T + 1), None);
        // No showing: the save.
        assert_eq!(pick(Some(T), None, T + 1), Some(T));
        assert_eq!(pick(None, None, T), None);
    }

    #[test]
    fn a_showing_counts_for_one_check() {
        // The only test that touches SHOWN.
        assert!(shown(Some(T - 8 * DAY_MS), T), "eight days away");
        assert_eq!(since(Some(T), T + 1_000), Some(T - 8 * DAY_MS));
        assert_eq!(since(Some(T), T + 2_000), Some(T), "taken by the first check");
        assert!(!shown(Some(T - DAY_MS), T), "a day away");
        assert!(!shown(None, T), "never seen");
        let _ = since(None, T);
    }

    #[test]
    fn a_file_with_nothing_the_person_saved_is_still_a_first_start() {
        assert!(untouched(br#"{"updateAway":false}"#), "kiri update --when-away, before the window ever opened");
        assert!(untouched(br#"{"updateAway":true}"#));
        assert!(untouched(b"{}"));
        // The window came on screen and was quit before anything was picked:
        // the language step still comes back, as when no file was written.
        assert!(untouched(br#"{"lastSeen":1800000000000}"#));
        assert!(untouched(br#"{"updateAway":false,"lastSeen":1}"#));
        assert!(!untouched(br#"{"lastSeen":1,"langAsked":true}"#), "the language step was answered");
        assert!(!untouched(br#"{"theme":"dark","stopOnQuit":false}"#), "the window saved a setting");
        assert!(!untouched(b"not json"), "unreadable: as before, a file that exists is not a first start");
        assert!(!untouched(b"[]"));
    }
}
