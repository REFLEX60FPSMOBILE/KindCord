//! Native keyboard state reported by the optional `kindcord-inject` library.
//!
//! `kindcord-inject` is loaded into Discord on Linux (`LD_PRELOAD`) and polls
//! the X11 keyboard map. It sends the Shift key state over a local Unix
//! datagram socket; the proxy forwards those reports here, and plugins
//! (`NoReplyMention`) read it while handling a request.
//!
//! Without the native bridge, or when its reports stop arriving, Shift counts
//! as released: behaviour falls back to the pure network defaults.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A report older than this counts as released. The injector sends one every
/// 50 ms, so a stale timestamp means the bridge stopped (Discord closed, X11
/// gone).
const FRESHNESS_MS: u64 = 1_500;

static SHIFT_HELD: AtomicBool = AtomicBool::new(false);
static SHIFT_UPDATED_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Record the Shift key state reported by the native bridge.
pub fn set_shift_held(held: bool) {
    // Store the state first, then publish it with the timestamp.
    SHIFT_HELD.store(held, Ordering::Relaxed);
    SHIFT_UPDATED_MS.store(now_ms().max(1), Ordering::Relaxed);
}

/// Forget the native key state (as if the bridge had never reported).
pub fn clear_shift() {
    SHIFT_HELD.store(false, Ordering::Relaxed);
    SHIFT_UPDATED_MS.store(0, Ordering::Relaxed);
}

/// Whether Shift is held according to a fresh report from the native bridge.
pub fn shift_held() -> bool {
    let updated = SHIFT_UPDATED_MS.load(Ordering::Relaxed);
    updated != 0
        && SHIFT_HELD.load(Ordering::Relaxed)
        && now_ms().saturating_sub(updated) < FRESHNESS_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    // Single test touching the process-wide state, so tests cannot race.
    #[test]
    fn reports_are_fresh_and_expire() {
        clear_shift();
        assert!(!shift_held());
        set_shift_held(true);
        assert!(shift_held());
        set_shift_held(false);
        assert!(!shift_held());
        clear_shift();
        // Simulate a stale report: held, but old timestamp.
        SHIFT_HELD.store(true, Ordering::Relaxed);
        SHIFT_UPDATED_MS.store(now_ms().saturating_sub(FRESHNESS_MS + 100), Ordering::Relaxed);
        assert!(!shift_held());
        clear_shift();
    }
}
