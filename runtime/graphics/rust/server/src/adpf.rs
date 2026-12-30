//! Adaptive frame-rate voting, render-thread ADPF selection, and work-duration pacing state
//! machine for the `GraphicsService` presenter thread. Android API 33+ ADPF
//! (`APerformanceHintManager`) bindings live in `asl_ndk_compat::adpf`.

use std::path::Path;
use std::time::Duration;

/// Cooldown after the last presented frame before clearing the SurfaceFlinger frame-rate vote
/// back to `0.0` (no preference) so idle displays drop to low-power refresh rates with zero
/// periodic wakeups.
pub const IDLE_TIMEOUT_NS: u64 = 200_000_000;

/// Hard cap on the number of threads attached to a single ADPF session so high-context stress
/// tests (e.g., 48 contexts) never exceed device PowerHAL session thread limits.
pub const MAX_ADPF_THREADS: usize = 16;

const MIN_REPORT_WORK_NS: i64 = 1_000_000;

/// Returns whether a Linux thread `comm` name belongs to the in-process rendering critical path
/// (`asl-vsync`, `gfxstream` `RenderThread*`, or Kumquat worker `asl-kq-*`).
pub fn is_adpf_render_thread_comm(comm: &str) -> bool {
    let trimmed = comm.trim();
    trimmed == "asl-vsync" || trimmed.starts_with("RenderThread") || trimmed.starts_with("asl-kq-")
}

/// Deduplicates, sorts ascending, and caps candidate render-thread TIDs at `MAX_ADPF_THREADS`,
/// always preserving `vsync_tid` (when positive) even if higher than other TIDs.
pub fn select_adpf_tids(vsync_tid: i32, candidates: impl IntoIterator<Item = i32>) -> Vec<i32> {
    let mut others: Vec<i32> = candidates
        .into_iter()
        .filter(|&tid| tid > 0 && tid != vsync_tid)
        .collect();
    others.sort_unstable();
    others.dedup();

    let cap_others = if vsync_tid > 0 {
        MAX_ADPF_THREADS - 1
    } else {
        MAX_ADPF_THREADS
    };
    others.truncate(cap_others);
    if vsync_tid > 0 {
        others.push(vsync_tid);
        others.sort_unstable();
    }
    others
}

/// Scans an in-process `/proc/self/task`-shaped directory for live `asl-vsync`, `RenderThread*`,
/// and `asl-kq-*` TIDs, returning a sorted, deduplicated list capped at `MAX_ADPF_THREADS`.
pub fn collect_render_tids_from_dir(task_dir: &Path, vsync_tid: i32) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir(task_dir) else {
        return select_adpf_tids(vsync_tid, std::iter::empty());
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(tid) = name.parse::<i32>() else {
            continue;
        };
        if tid <= 0 || tid == vsync_tid {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm"))
            && is_adpf_render_thread_comm(&comm)
        {
            candidates.push(tid);
        }
    }
    select_adpf_tids(vsync_tid, candidates)
}

/// Scans `/proc/self/task/*/comm` strictly within the current process for render-pipeline TIDs.
pub fn collect_render_tids(vsync_tid: i32) -> Vec<i32> {
    collect_render_tids_from_dir(Path::new("/proc/self/task"), vsync_tid)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FramePacingAction {
    pub report_work_ns: Option<i64>,
    pub desired_frame_rate_hz: Option<f32>,
}

/// Pure state tracker governing active/idle frame-rate votes and ADPF work-duration estimates.
pub struct FramePacingTracker {
    refresh_mhz: u32,
    last_frame_start_ns: Option<u64>,
    voted_rate_hz: Option<f32>,
}

impl FramePacingTracker {
    pub fn new(refresh_mhz: u32) -> Self {
        Self {
            refresh_mhz: refresh_mhz.max(1_000),
            last_frame_start_ns: None,
            voted_rate_hz: None,
        }
    }

    pub fn target_duration_ns(&self) -> i64 {
        crate::vsync::pacing::period_ns_from_refresh_mhz(self.refresh_mhz) as i64
    }

    pub fn refresh_mhz(&self) -> u32 {
        self.refresh_mhz
    }

    pub fn refresh_hz(&self) -> f32 {
        self.refresh_mhz as f32 / 1_000.0
    }

    /// Returns whether frames are currently actively pacing (a non-zero refresh-rate vote is live).
    pub fn is_active(&self) -> bool {
        self.voted_rate_hz.is_some_and(|hz| hz > 0.0)
    }

    /// Updates the display refresh rate. Returns `(new_target_ns, updated_active_rate_hz)` when
    /// the refresh rate actually changed.
    pub fn set_refresh_mhz(&mut self, refresh_mhz: u32) -> (Option<i64>, Option<f32>) {
        let clamped = refresh_mhz.max(1_000);
        if self.refresh_mhz == clamped {
            return (None, None);
        }
        self.refresh_mhz = clamped;
        let active_vote = if self.is_active() {
            let hz = self.refresh_hz();
            self.voted_rate_hz = Some(hz);
            Some(hz)
        } else {
            None
        };
        (Some(self.target_duration_ns()), active_vote)
    }

    /// Records a presented frame spanning `[frame_start_ns, frame_end_ns]` and returns any
    /// ADPF work report and SurfaceFlinger frame-rate vote transition to apply.
    pub fn on_frame_presented(
        &mut self,
        frame_start_ns: u64,
        frame_end_ns: u64,
    ) -> FramePacingAction {
        let present_ns = frame_end_ns.saturating_sub(frame_start_ns);
        let inter_frame_ns = self.last_frame_start_ns.and_then(|prev| {
            let delta = frame_start_ns.saturating_sub(prev);
            (delta > 0 && delta <= IDLE_TIMEOUT_NS).then_some(delta)
        });
        self.last_frame_start_ns = Some(frame_start_ns);

        let target = self.target_duration_ns();
        let raw_work = present_ns.max(inter_frame_ns.unwrap_or(0));
        let report_work_ns = (raw_work > 0)
            .then(|| (raw_work.min(i64::MAX as u64) as i64).clamp(MIN_REPORT_WORK_NS, target * 2));

        let hz = self.refresh_hz();
        let desired_frame_rate_hz = if self.voted_rate_hz != Some(hz) {
            self.voted_rate_hz = Some(hz);
            Some(hz)
        } else {
            None
        };
        FramePacingAction {
            report_work_ns,
            desired_frame_rate_hz,
        }
    }

    /// Returns the remaining timeout until the active frame-rate vote should be cleared to `0.0`,
    /// or `None` once already idle so the presenter looper sleeps indefinitely with zero wakeups.
    pub fn idle_timeout_remaining(&self, now_ns: u64) -> Option<Duration> {
        if !self.is_active() {
            return None;
        }
        let last = self.last_frame_start_ns?;
        let elapsed = now_ns.saturating_sub(last);
        Some(Duration::from_nanos(
            IDLE_TIMEOUT_NS.saturating_sub(elapsed),
        ))
    }

    /// Checks whether the idle cooldown has elapsed and returns `Some(0.0)` once to clear the vote.
    pub fn check_idle(&mut self, now_ns: u64) -> Option<f32> {
        if !self.is_active() {
            return None;
        }
        let last = self.last_frame_start_ns?;
        if now_ns.saturating_sub(last) < IDLE_TIMEOUT_NS {
            return None;
        }
        self.last_frame_start_ns = None;
        self.voted_rate_hz = Some(0.0);
        Some(0.0)
    }

    /// Resets pacing state on surface detach, returning `Some(0.0)` if a non-zero vote was active.
    pub fn on_detach(&mut self) -> Option<f32> {
        self.last_frame_start_ns = None;
        self.voted_rate_hz
            .take()
            .filter(|&hz| hz > 0.0)
            .map(|_| 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn make_temp_task_dir() -> std::path::PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "asl-adpf-task-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp task dir");
        dir
    }

    #[test]
    fn frame_pacing_votes_active_rate_clamps_work_and_clears_on_idle() {
        let mut tracker = FramePacingTracker::new(120_000);
        assert_eq!(tracker.target_duration_ns(), 8_333_333);
        assert!(!tracker.is_active());
        assert!(tracker.idle_timeout_remaining(0).is_none());

        // First frame transitions idle -> active and requests 120 Hz.
        let a1 = tracker.on_frame_presented(1_000_000_000, 1_000_200_000);
        assert!(tracker.is_active());
        assert_eq!(a1.desired_frame_rate_hz, Some(120.0));
        assert_eq!(a1.report_work_ns, Some(MIN_REPORT_WORK_NS));

        // Second frame 16 ms later reports clamped work (16 ms <= 2 * 8.33 ms) without re-voting.
        let a2 = tracker.on_frame_presented(1_016_000_000, 1_016_300_000);
        assert_eq!(a2.desired_frame_rate_hz, None);
        assert_eq!(a2.report_work_ns, Some(16_000_000));

        // Third frame 50 ms later clamps to 2 * target_duration_ns.
        let a3 = tracker.on_frame_presented(1_066_000_000, 1_066_100_000);
        assert_eq!(a3.report_work_ns, Some(8_333_333 * 2));

        // Refresh rate change while active updates both target and frame-rate vote.
        let (new_target, new_vote) = tracker.set_refresh_mhz(60_000);
        assert_eq!(new_target, Some(16_666_666));
        assert_eq!(new_vote, Some(60.0));

        // Before 200 ms idle deadline: still active, returns positive remaining duration.
        assert_eq!(
            tracker.idle_timeout_remaining(1_166_000_000),
            Some(Duration::from_millis(100))
        );
        assert_eq!(tracker.check_idle(1_166_000_000), None);

        // At 200 ms idle deadline: clears vote to 0.0 and stops requesting poll timeouts.
        assert_eq!(tracker.check_idle(1_266_000_000), Some(0.0));
        assert!(!tracker.is_active());
        assert!(tracker.idle_timeout_remaining(1_266_000_000).is_none());
        assert_eq!(tracker.check_idle(1_500_000_000), None);
    }

    #[test]
    fn detach_clears_active_vote_only_when_non_zero() {
        let mut tracker = FramePacingTracker::new(90_000);
        assert_eq!(tracker.on_detach(), None);
        let _ = tracker.on_frame_presented(10_000_000, 10_500_000);
        assert!(tracker.is_active());
        assert_eq!(tracker.on_detach(), Some(0.0));
        assert!(!tracker.is_active());
        assert_eq!(tracker.on_detach(), None);
    }

    #[test]
    fn select_adpf_tids_dedups_sorts_caps_at_16_and_preserves_vsync_tid() {
        // 48 candidate TIDs (plus duplicates and invalid <= 0 entries) with vsync_tid higher than all.
        let mut candidates: Vec<i32> = (100..148).collect();
        candidates.extend([0, -1, 100, 101, 999]);
        let selected = select_adpf_tids(999, candidates);
        assert_eq!(selected.len(), MAX_ADPF_THREADS);
        assert!(selected.contains(&999));
        assert_eq!(
            selected,
            vec![
                100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 999
            ]
        );
    }

    #[test]
    fn collect_render_tids_from_dir_filters_comms_and_caps_total() {
        let dir = make_temp_task_dir();
        let entries = [
            ("500", "asl-vsync\n"),
            ("501", "RenderThread\n"),
            ("502", "RenderThread-10\n"),
            ("503", "asl-kq-2\n"),
            ("504", "Binder:500_1\n"),
            ("505", "asl-kumquat\n"),
            ("506", "tokio-runtime-w\n"),
            ("not-a-tid", "RenderThread-99\n"),
        ];
        for (tid, comm) in entries {
            let sub = dir.join(tid);
            fs::create_dir_all(&sub).expect("create tid dir");
            fs::write(sub.join("comm"), comm).expect("write comm");
        }
        // Add 20 more RenderThreads to verify capping at 16.
        for extra in 600..620 {
            let sub = dir.join(extra.to_string());
            fs::create_dir_all(&sub).expect("create extra tid dir");
            fs::write(sub.join("comm"), format!("RenderThread-{extra}\n")).expect("write comm");
        }

        let got = collect_render_tids_from_dir(&dir, 500);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(got.len(), MAX_ADPF_THREADS);
        assert_eq!(
            got,
            vec![
                500, 501, 502, 503, 600, 601, 602, 603, 604, 605, 606, 607, 608, 609, 610, 611
            ]
        );
    }
}
