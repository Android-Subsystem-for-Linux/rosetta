//! `latchTime`-aligned external-display VBlank phase scheduler.
//!
//! Android NDK `AChoreographer` is bound to Display 0 (the built-in phone panel). When presenting
//! to an external display whose refresh rate differs from Display 0 (e.g., 120 Hz phone driving a
//! 60 Hz monitor, or 60 Hz phone driving a 144 Hz monitor), idle `WAIT_VBLANK` and Tier 2 EGL
//! swaps pace directly against `ALooper_pollOnce` timeouts aligned to real hardware `latchTime`
//! timestamps reported by SurfaceFlinger `OnCommit`/`OnComplete`.

use std::time::Duration;

const NS_PER_MS: u64 = 1_000_000;

/// Returns the VBlank period in nanoseconds for a display refresh rate in milli-Hz.
pub fn period_ns_from_refresh_mhz(refresh_mhz: u32) -> u64 {
    1_000_000_000_000u64 / u64::from(refresh_mhz.max(1_000))
}

/// Computes the earliest phase-aligned deadline `anchor_ns + k * period_ns` strictly greater than
/// `after_ns` (works for both past and future `anchor_ns`).
pub fn next_phase_deadline_ns(after_ns: u64, anchor_ns: u64, period_ns: u64) -> u64 {
    let period = period_ns.max(1);
    if after_ns >= anchor_ns {
        let steps = (after_ns - anchor_ns) / period + 1;
        anchor_ns.saturating_add(steps.saturating_mul(period))
    } else {
        let rem = (anchor_ns - after_ns) % period;
        let delta = if rem == 0 { period } else { rem };
        after_ns.saturating_add(delta)
    }
}

/// Computes the latest phase-aligned timestamp `anchor_ns + k * period_ns <= now_ns`.
fn latest_phase_at_or_before(now_ns: u64, anchor_ns: u64, period_ns: u64) -> u64 {
    let period = period_ns.max(1);
    if now_ns >= anchor_ns {
        let steps = (now_ns - anchor_ns) / period;
        anchor_ns.saturating_add(steps.saturating_mul(period))
    } else {
        let steps = (anchor_ns - now_ns).div_ceil(period);
        anchor_ns.saturating_sub(steps.saturating_mul(period))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalVblankPoll {
    /// Deadline reached; emit VBlank / present with this phase-aligned monotonic timestamp.
    Ready { vsync_ts_ns: u64 },
    /// Sleep `ALooper_pollOnce` for at most this duration before polling again.
    Wait(Duration),
}

/// Stateful phase pacer for external displays driven by `ALooper` timeouts.
#[derive(Default)]
pub struct ExternalVblankPacer {
    armed_deadline_ns: Option<u64>,
    armed_anchor_ns: u64,
    armed_refresh_mhz: u32,
    last_fired_deadline_ns: u64,
}

impl ExternalVblankPacer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates whether the next external-display VBlank deadline has elapsed or returns the
    /// millisecond-ceiled wait duration for `ALooper_pollOnce` (preventing sub-ms busy-spins).
    pub fn poll(
        &mut self,
        now_ns: u64,
        last_latch_ns: u64,
        refresh_mhz: u32,
    ) -> ExternalVblankPoll {
        let resolved_mhz = refresh_mhz.max(1_000);
        let period_ns = period_ns_from_refresh_mhz(resolved_mhz);
        let anchor_ns = if last_latch_ns > 0 {
            last_latch_ns
        } else if self.last_fired_deadline_ns > 0 {
            self.last_fired_deadline_ns
        } else if self.armed_anchor_ns > 0 {
            self.armed_anchor_ns
        } else {
            now_ns
        };

        let needs_rearm = self.armed_deadline_ns.is_none()
            || self.armed_anchor_ns != anchor_ns
            || self.armed_refresh_mhz != resolved_mhz;
        if needs_rearm {
            let reference = now_ns.max(self.last_fired_deadline_ns);
            let deadline = next_phase_deadline_ns(reference, anchor_ns, period_ns);
            self.armed_deadline_ns = Some(deadline);
            self.armed_anchor_ns = anchor_ns;
            self.armed_refresh_mhz = resolved_mhz;
        }

        let deadline = self.armed_deadline_ns.expect("armed above");
        if now_ns >= deadline {
            let ts = latest_phase_at_or_before(now_ns, anchor_ns, period_ns).max(deadline);
            self.last_fired_deadline_ns = ts;
            self.armed_deadline_ns = None;
            ExternalVblankPoll::Ready { vsync_ts_ns: ts }
        } else {
            let remaining_ns = deadline - now_ns;
            let sleep_ms = remaining_ns.div_ceil(NS_PER_MS).max(1);
            ExternalVblankPoll::Wait(Duration::from_millis(sleep_ms))
        }
    }

    /// Clears any armed deadline when idle or when the display refresh rate changes.
    pub fn cancel_pending(&mut self) {
        self.armed_deadline_ns = None;
    }

    /// Clears all phase history on surface attach/detach.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_deadline_handles_past_exact_and_future_anchors() {
        let period = period_ns_from_refresh_mhz(60_000);
        assert_eq!(period, 16_666_666);

        // Anchor in the past: snaps to the next multiple strictly after `after_ns`.
        assert_eq!(
            next_phase_deadline_ns(1_005_000_000, 1_000_000_000, period),
            1_016_666_666
        );
        // Exact boundary advances by one full period.
        assert_eq!(
            next_phase_deadline_ns(1_016_666_666, 1_000_000_000, period),
            1_033_333_332
        );
        // Future anchor within one period lands directly on it.
        assert_eq!(
            next_phase_deadline_ns(1_005_000_000, 1_010_000_000, period),
            1_010_000_000
        );
        // Future anchor multiple periods ahead aligns modulo period.
        assert_eq!(
            next_phase_deadline_ns(1_005_000_000, 1_000_000_000 + 3 * period, period),
            1_016_666_666
        );
    }

    #[test]
    fn external_pacer_maintains_exact_60hz_and_144hz_average_cadence() {
        for (refresh_mhz, expected_period_ns, ticks) in
            [(60_000u32, 16_666_666u64, 60u64), (144_000, 6_944_444, 144)]
        {
            let mut pacer = ExternalVblankPacer::new();
            let latch = 1_000_000_000u64;
            let mut now = latch;
            let mut prev_ts = latch;
            for _ in 0..ticks {
                let wait = match pacer.poll(now, latch, refresh_mhz) {
                    ExternalVblankPoll::Wait(d) => d,
                    ExternalVblankPoll::Ready { .. } => panic!("expected Wait before tick"),
                };
                assert!(wait >= Duration::from_millis(1));
                now += wait.as_nanos() as u64;
                match pacer.poll(now, latch, refresh_mhz) {
                    ExternalVblankPoll::Ready { vsync_ts_ns } => {
                        assert!(vsync_ts_ns <= now);
                        assert_eq!(vsync_ts_ns - prev_ts, expected_period_ns);
                        prev_ts = vsync_ts_ns;
                    }
                    ExternalVblankPoll::Wait(d) => {
                        panic!("expected Ready after waiting {wait:?}, still had {d:?}")
                    }
                }
            }
            // Total wall-clock elapsed over 1 second of ticks must be within 1 ms of 1 second.
            let elapsed_ns = now - latch;
            assert!(
                elapsed_ns.abs_diff(ticks * expected_period_ns) <= NS_PER_MS,
                "refresh={refresh_mhz}: elapsed={elapsed_ns}, target={}",
                ticks * expected_period_ns
            );
        }
    }

    #[test]
    fn bootstrap_without_latch_does_not_drift_on_spurious_wakeups() {
        let mut pacer = ExternalVblankPacer::new();
        let t0 = 5_000_000_000u64;
        assert_eq!(
            pacer.poll(t0, 0, 60_000),
            ExternalVblankPoll::Wait(Duration::from_millis(17))
        );
        // Spurious wakeup 10 ms later must shrink remaining wait rather than pushing deadline out.
        assert_eq!(
            pacer.poll(t0 + 10_000_000, 0, 60_000),
            ExternalVblankPoll::Wait(Duration::from_millis(7))
        );
        // Reaching deadline fires at the exact bootstrapped phase.
        assert_eq!(
            pacer.poll(t0 + 17_000_000, 0, 60_000),
            ExternalVblankPoll::Ready {
                vsync_ts_ns: t0 + 16_666_666
            }
        );
    }

    #[test]
    fn real_latch_reanchors_phase_and_late_wakeup_skips_stale_ticks() {
        let mut pacer = ExternalVblankPacer::new();
        let period = period_ns_from_refresh_mhz(60_000);
        let latch1 = 2_000_000_000u64;
        assert_eq!(
            pacer.poll(latch1 + 2_000_000, latch1, 60_000),
            ExternalVblankPoll::Wait(Duration::from_millis(15))
        );

        // Real hardware latch shifts phase by +4 ms.
        let latch2 = latch1 + 4_000_000;
        assert_eq!(
            pacer.poll(latch2 + 1_000_000, latch2, 60_000),
            ExternalVblankPoll::Wait(Duration::from_millis(16))
        );

        // Simulate a 40 ms stall (>2 periods late): fires once at the latest grid point <= now.
        let stalled_now = latch2 + 2 * period + 5_000_000;
        assert_eq!(
            pacer.poll(stalled_now, latch2, 60_000),
            ExternalVblankPoll::Ready {
                vsync_ts_ns: latch2 + 2 * period
            }
        );
        // Next poll sleeps until period 3 (~12 ms remaining), not immediately.
        assert_eq!(
            pacer.poll(stalled_now, latch2, 60_000),
            ExternalVblankPoll::Wait(Duration::from_millis(12))
        );
    }

    #[test]
    fn dynamic_refresh_change_and_reset_recompute_deadline() {
        let mut pacer = ExternalVblankPacer::new();
        let latch = 3_000_000_000u64;
        // Start at 60 Hz (~16.67 ms period).
        assert_eq!(
            pacer.poll(latch + 1_000_000, latch, 60_000),
            ExternalVblankPoll::Wait(Duration::from_millis(16))
        );
        // Hot-switch to 120 Hz (~8.33 ms period): deadline shrinks immediately.
        assert_eq!(
            pacer.poll(latch + 1_000_000, latch, 120_000),
            ExternalVblankPoll::Wait(Duration::from_millis(8))
        );
        pacer.reset();
        assert_eq!(
            pacer.poll(latch + 1_000_000, 0, 120_000),
            ExternalVblankPoll::Wait(Duration::from_millis(9))
        );
    }
}
