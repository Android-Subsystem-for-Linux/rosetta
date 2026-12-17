//! Adaptive frame-rate voting state machine and optional Android API 33+ ADPF
//! (`APerformanceHintManager`) session for the in-process `DisplayRole` presenter thread.
//!
//! All `APerformanceHint_*` symbols are resolved dynamically from `libandroid.so` via `dlsym`
//! so the shared library keeps zero post-API-29 ELF imports and degrades cleanly to a no-op on
//! API < 33 or devices whose PowerHAL does not advertise hint sessions (`preferredRate <= 0`).

use std::time::Duration;

/// Cooldown after the last presented frame before clearing the SurfaceFlinger frame-rate vote
/// back to `0.0` (no preference) so idle displays drop to low-power refresh rates with zero
/// periodic wakeups.
pub const IDLE_TIMEOUT_NS: u64 = 200_000_000;

const MIN_REPORT_WORK_NS: i64 = 1_000_000;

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
        1_000_000_000_000i64 / i64::from(self.refresh_mhz)
    }

    pub fn refresh_hz(&self) -> f32 {
        self.refresh_mhz as f32 / 1_000.0
    }

    /// Updates the display refresh rate. Returns `(new_target_ns, updated_active_rate_hz)` when
    /// the refresh rate actually changed.
    pub fn set_refresh_mhz(&mut self, refresh_mhz: u32) -> (Option<i64>, Option<f32>) {
        let clamped = refresh_mhz.max(1_000);
        if self.refresh_mhz == clamped {
            return (None, None);
        }
        self.refresh_mhz = clamped;
        let active_vote = if self.voted_rate_hz.is_some_and(|hz| hz > 0.0) {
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
        if !self.voted_rate_hz.is_some_and(|hz| hz > 0.0) {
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
        if !self.voted_rate_hz.is_some_and(|hz| hz > 0.0) {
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

#[cfg(all(target_os = "android", feature = "android-display"))]
mod android_adpf {
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use log::{debug, info};

    use crate::presenter::surface_control_api::{libandroid_handle, load_sym};

    #[repr(C)]
    struct APerformanceHintManager {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct APerformanceHintSession {
        _private: [u8; 0],
    }

    struct AdpfApi {
        get_manager: unsafe extern "C" fn() -> *mut APerformanceHintManager,
        create_session: unsafe extern "C" fn(
            *mut APerformanceHintManager,
            *const i32,
            usize,
            i64,
        ) -> *mut APerformanceHintSession,
        get_preferred_update_rate_nanos: unsafe extern "C" fn(*mut APerformanceHintManager) -> i64,
        update_target_work_duration:
            unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> libc::c_int,
        report_actual_work_duration:
            unsafe extern "C" fn(*mut APerformanceHintSession, i64) -> libc::c_int,
        close_session: unsafe extern "C" fn(*mut APerformanceHintSession),
    }

    // SAFETY: Immutable process-lifetime function pointers resolved from `libandroid.so`.
    unsafe impl Send for AdpfApi {}
    // SAFETY: Function pointers are immutable after `OnceLock` initialization.
    unsafe impl Sync for AdpfApi {}

    fn adpf_api() -> Option<&'static AdpfApi> {
        static API: OnceLock<Option<AdpfApi>> = OnceLock::new();
        API.get_or_init(|| {
            let handle = libandroid_handle();
            Some(AdpfApi {
                get_manager: load_sym(handle, c"APerformanceHint_getManager")?,
                create_session: load_sym(handle, c"APerformanceHint_createSession")?,
                get_preferred_update_rate_nanos: load_sym(
                    handle,
                    c"APerformanceHint_getPreferredUpdateRateNanos",
                )?,
                update_target_work_duration: load_sym(
                    handle,
                    c"APerformanceHint_updateTargetWorkDuration",
                )?,
                report_actual_work_duration: load_sym(
                    handle,
                    c"APerformanceHint_reportActualWorkDuration",
                )?,
                close_session: load_sym(handle, c"APerformanceHint_closeSession")?,
            })
        })
        .as_ref()
    }

    /// In-process ADPF `APerformanceHintSession` bound exclusively to `rosetta-vsync`.
    pub(crate) struct AdpfSession {
        api: &'static AdpfApi,
        session: NonNull<APerformanceHintSession>,
        preferred_update_rate_ns: u64,
        last_report_ns: u64,
    }

    impl AdpfSession {
        pub(crate) fn try_open(tid: i32, target_duration_ns: i64) -> Option<Self> {
            let api = adpf_api()?;
            if tid <= 0 || target_duration_ns <= 0 {
                return None;
            }
            // SAFETY: `APerformanceHint_getManager` returns a process-global singleton or null.
            let mgr = unsafe { (api.get_manager)() };
            if mgr.is_null() {
                debug!("ADPF unavailable: APerformanceHint_getManager returned null");
                return None;
            }
            // SAFETY: `mgr` is a live non-null `APerformanceHintManager*`.
            let preferred_rate = unsafe { (api.get_preferred_update_rate_nanos)(mgr) };
            if preferred_rate <= 0 {
                debug!(
                    "ADPF hint session unsupported by device PowerHAL (preferred_rate={preferred_rate})"
                );
                return None;
            }
            let tids = [tid];
            // SAFETY: `mgr` is valid and `tids` holds one live in-process TID.
            let raw =
                unsafe { (api.create_session)(mgr, tids.as_ptr(), tids.len(), target_duration_ns) };
            let session = NonNull::new(raw)?;
            info!(
                "ADPF session opened for vsync tid={tid} target={}us preferred_rate={}us",
                target_duration_ns / 1_000,
                preferred_rate / 1_000
            );
            Some(Self {
                api,
                session,
                preferred_update_rate_ns: preferred_rate as u64,
                last_report_ns: 0,
            })
        }

        pub(crate) fn update_target_duration(&mut self, target_duration_ns: i64) {
            if target_duration_ns <= 0 {
                return;
            }
            // SAFETY: `self.session` is owned and live until `Drop`.
            let _ = unsafe {
                (self.api.update_target_work_duration)(self.session.as_ptr(), target_duration_ns)
            };
        }

        pub(crate) fn report_work_duration(&mut self, work_ns: i64, now_ns: u64) {
            if work_ns <= 0 {
                return;
            }
            if self.last_report_ns != 0
                && now_ns.saturating_sub(self.last_report_ns) < self.preferred_update_rate_ns
            {
                return;
            }
            self.last_report_ns = now_ns;
            // SAFETY: `self.session` is owned and live until `Drop`.
            let _ =
                unsafe { (self.api.report_actual_work_duration)(self.session.as_ptr(), work_ns) };
        }
    }

    impl Drop for AdpfSession {
        fn drop(&mut self) {
            // SAFETY: Closing the owned `APerformanceHintSession` exactly once.
            unsafe {
                (self.api.close_session)(self.session.as_ptr());
            }
        }
    }

    pub(crate) fn current_thread_tid() -> i32 {
        // SAFETY: `SYS_gettid` takes no arguments and always returns the calling thread's kernel TID.
        unsafe { libc::syscall(libc::SYS_gettid) as i32 }
    }
}

#[cfg(all(target_os = "android", feature = "android-display"))]
pub(crate) use android_adpf::{AdpfSession, current_thread_tid};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_pacing_votes_active_rate_clamps_work_and_clears_on_idle() {
        let mut tracker = FramePacingTracker::new(120_000);
        assert_eq!(tracker.target_duration_ns(), 8_333_333);
        assert!(tracker.idle_timeout_remaining(0).is_none());

        // First frame transitions idle -> active and requests 120 Hz.
        let a1 = tracker.on_frame_presented(1_000_000_000, 1_000_200_000);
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
        assert!(tracker.idle_timeout_remaining(1_266_000_000).is_none());
        assert_eq!(tracker.check_idle(1_500_000_000), None);
    }

    #[test]
    fn detach_clears_active_vote_only_when_non_zero() {
        let mut tracker = FramePacingTracker::new(90_000);
        assert_eq!(tracker.on_detach(), None);
        let _ = tracker.on_frame_presented(10_000_000, 10_500_000);
        assert_eq!(tracker.on_detach(), Some(0.0));
        assert_eq!(tracker.on_detach(), None);
    }
}
