//! Optional Android API 33+ ADPF (`APerformanceHintManager`) session wrapper.
//!
//! Resolves `APerformanceHint_*` dynamically from `libandroid.so` via `dlsym` and degrades cleanly
//! to `None` on Android API < 33 or devices whose PowerHAL does not advertise hint sessions.

/// Minimum interval between consecutive `APerformanceHint_notifyWorkloadIncrease` hints to stay
/// inside Android 16's per-app rate limiter and avoid `EBUSY`.
pub const WORKLOAD_HINT_COOLDOWN_NS: u64 = 250_000_000;

/// Filters non-positive TIDs, sorts ascending, and removes duplicates.
pub fn normalize_tids(tids: &[i32]) -> Vec<i32> {
    let mut out: Vec<i32> = tids.iter().copied().filter(|&tid| tid > 0).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Returns whether enough time has elapsed since `last_hint_ns` to emit another workload hint.
pub fn workload_hint_allowed(last_hint_ns: u64, now_ns: u64, cooldown_ns: u64) -> bool {
    last_hint_ns == 0 || now_ns.saturating_sub(last_hint_ns) >= cooldown_ns
}

#[cfg(target_os = "android")]
mod android {
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use log::{debug, info};

    use crate::dl::{libandroid, load_bindgen_fn};

    use super::{WORKLOAD_HINT_COOLDOWN_NS, normalize_tids, workload_hint_allowed};

    #[allow(
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        dead_code,
        clippy::all,
        reason = "bindgen output from NDK <android/performance_hint.h> (API 36)"
    )]
    mod sys {
        include!(concat!(env!("OUT_DIR"), "/adpf_sys.rs"));
    }

    use sys::{APerformanceHintManager, APerformanceHintSession};

    const _: () = assert!(std::mem::size_of::<libc::pid_t>() == std::mem::size_of::<i32>());

    trait UnwrapOption {
        type Inner;
    }

    impl<T> UnwrapOption for Option<T> {
        type Inner = T;
    }

    type RequiredFn<T> = <T as UnwrapOption>::Inner;

    struct AdpfApi {
        get_manager: RequiredFn<sys::AslAdpfGetManagerFn>,
        create_session: RequiredFn<sys::AslAdpfCreateSessionFn>,
        get_preferred_update_rate_nanos: RequiredFn<sys::AslAdpfGetPreferredRateFn>,
        update_target_work_duration: RequiredFn<sys::AslAdpfUpdateTargetFn>,
        report_actual_work_duration: RequiredFn<sys::AslAdpfReportActualFn>,
        close_session: RequiredFn<sys::AslAdpfCloseSessionFn>,
        set_threads: sys::AslAdpfSetThreadsFn,
        notify_workload_increase: sys::AslAdpfNotifyWorkloadIncreaseFn,
    }

    // SAFETY: Immutable process-lifetime function pointers resolved from `libandroid.so`.
    unsafe impl Send for AdpfApi {}
    // SAFETY: Function pointers are immutable after `OnceLock` initialization.
    unsafe impl Sync for AdpfApi {}

    fn adpf_api() -> Option<&'static AdpfApi> {
        static API: OnceLock<Option<AdpfApi>> = OnceLock::new();
        API.get_or_init(|| {
            let lib = libandroid();
            // SAFETY: Function pointer typedefs are generated directly from NDK `<android/performance_hint.h>`.
            unsafe {
                Some(AdpfApi {
                    get_manager: load_bindgen_fn::<sys::AslAdpfGetManagerFn>(
                        lib,
                        c"APerformanceHint_getManager",
                    )?,
                    create_session: load_bindgen_fn::<sys::AslAdpfCreateSessionFn>(
                        lib,
                        c"APerformanceHint_createSession",
                    )?,
                    get_preferred_update_rate_nanos: load_bindgen_fn::<
                        sys::AslAdpfGetPreferredRateFn,
                    >(
                        lib,
                        c"APerformanceHint_getPreferredUpdateRateNanos",
                    )?,
                    update_target_work_duration: load_bindgen_fn::<sys::AslAdpfUpdateTargetFn>(
                        lib,
                        c"APerformanceHint_updateTargetWorkDuration",
                    )?,
                    report_actual_work_duration: load_bindgen_fn::<sys::AslAdpfReportActualFn>(
                        lib,
                        c"APerformanceHint_reportActualWorkDuration",
                    )?,
                    close_session: load_bindgen_fn::<sys::AslAdpfCloseSessionFn>(
                        lib,
                        c"APerformanceHint_closeSession",
                    )?,
                    set_threads: load_bindgen_fn(lib, c"APerformanceHint_setThreads"),
                    notify_workload_increase: load_bindgen_fn(
                        lib,
                        c"APerformanceHint_notifyWorkloadIncrease",
                    ),
                })
            }
        })
        .as_ref()
    }

    fn resolve_manager(api: &AdpfApi) -> Option<(NonNull<APerformanceHintManager>, u64)> {
        // SAFETY: `APerformanceHint_getManager` returns a process-global singleton or null.
        let mgr = NonNull::new(unsafe { (api.get_manager)() });
        let Some(mgr) = mgr else {
            debug!("ADPF unavailable: APerformanceHint_getManager returned null");
            return None;
        };
        // SAFETY: `mgr` is a live non-null `APerformanceHintManager*`.
        let preferred_rate = unsafe { (api.get_preferred_update_rate_nanos)(mgr.as_ptr()) };
        if preferred_rate <= 0 {
            debug!(
                "ADPF hint session unsupported by device PowerHAL (preferred_rate={preferred_rate})"
            );
            return None;
        }
        Some((mgr, preferred_rate as u64))
    }

    /// Owned Android ADPF `APerformanceHintSession` bound to a set of in-process worker threads.
    pub struct AdpfSession {
        api: &'static AdpfApi,
        manager: NonNull<APerformanceHintManager>,
        session: NonNull<APerformanceHintSession>,
        tids: Vec<i32>,
        target_duration_ns: i64,
        preferred_update_rate_ns: u64,
        last_report_ns: u64,
        last_workload_hint_ns: u64,
    }

    impl AdpfSession {
        /// Returns whether this device exposes API 33+ ADPF symbols and a PowerHAL advertising
        /// positive hint session update rate, without opening a session or scanning `/proc`.
        pub fn is_supported() -> bool {
            adpf_api().and_then(resolve_manager).is_some()
        }

        /// Opens an ADPF performance hint session for in-process `tids` with the given target duration.
        /// Returns `None` on API < 33, unsupported PowerHALs, or invalid arguments.
        pub fn try_open(tids: &[i32], target_duration_ns: i64) -> Option<Self> {
            let normalized = normalize_tids(tids);
            if normalized.is_empty() || target_duration_ns <= 0 {
                return None;
            }
            let api = adpf_api()?;
            let (manager, preferred_update_rate_ns) = resolve_manager(api)?;
            // SAFETY: `manager` is valid and `normalized` holds non-empty live in-process TIDs.
            let raw = unsafe {
                (api.create_session)(
                    manager.as_ptr(),
                    normalized.as_ptr(),
                    normalized.len(),
                    target_duration_ns,
                )
            };
            let session = NonNull::new(raw)?;
            info!(
                "ADPF session opened for {} threads ({:?}) target={}us preferred_rate={}us set_threads={} workload_hint={}",
                normalized.len(),
                normalized,
                target_duration_ns / 1_000,
                preferred_update_rate_ns / 1_000,
                api.set_threads.is_some(),
                api.notify_workload_increase.is_some(),
            );
            Some(Self {
                api,
                manager,
                session,
                tids: normalized,
                target_duration_ns,
                preferred_update_rate_ns,
                last_report_ns: 0,
                last_workload_hint_ns: 0,
            })
        }

        /// Returns whether the runtime exposes API 36+ `APerformanceHint_notifyWorkloadIncrease`.
        pub fn supports_workload_hints(&self) -> bool {
            self.api.notify_workload_increase.is_some()
        }

        /// Updates the session's target work duration in nanoseconds.
        pub fn update_target_duration(&mut self, target_duration_ns: i64) {
            if target_duration_ns <= 0 {
                return;
            }
            self.target_duration_ns = target_duration_ns;
            // SAFETY: `self.session` is owned and live until `Drop`.
            let rc = unsafe {
                (self.api.update_target_work_duration)(self.session.as_ptr(), target_duration_ns)
            };
            if rc != 0 {
                debug!("APerformanceHint_updateTargetWorkDuration returned rc={rc}");
            }
        }

        /// Replaces the in-process thread list tracked by this ADPF session.
        ///
        /// No-op when the normalized TID set is empty or unchanged. Uses `APerformanceHint_setThreads`
        /// on API 34+, and falls back to reopening the session on API 33. On failure, logs at debug
        /// level and retains the existing live session.
        pub fn set_threads(&mut self, tids: &[i32]) -> Result<(), libc::c_int> {
            let normalized = normalize_tids(tids);
            if normalized.is_empty() || normalized == self.tids {
                return Ok(());
            }
            if let Some(set_threads) = self.api.set_threads {
                // SAFETY: `self.session` is live and `normalized` is a valid non-empty array of
                // `pid_t`-sized in-process TIDs.
                let rc = unsafe {
                    set_threads(
                        self.session.as_ptr(),
                        normalized.as_ptr().cast::<libc::pid_t>(),
                        normalized.len(),
                    )
                };
                if rc == 0 {
                    self.tids = normalized;
                    debug!(
                        "ADPF session threads updated: count={} tids={:?}",
                        self.tids.len(),
                        self.tids
                    );
                    Ok(())
                } else {
                    debug!(
                        "APerformanceHint_setThreads failed (rc={rc}, count={}); keeping existing session",
                        normalized.len()
                    );
                    Err(rc)
                }
            } else {
                // API 33 lacks `APerformanceHint_setThreads`; recreate session with the new TID set.
                // SAFETY: `self.manager` is the process-global manager singleton and `normalized`
                // holds valid in-process TIDs.
                let raw = unsafe {
                    (self.api.create_session)(
                        self.manager.as_ptr(),
                        normalized.as_ptr(),
                        normalized.len(),
                        self.target_duration_ns,
                    )
                };
                if let Some(new_session) = NonNull::new(raw) {
                    // SAFETY: Closing the previously owned session handle exactly once.
                    unsafe {
                        (self.api.close_session)(self.session.as_ptr());
                    }
                    self.session = new_session;
                    self.tids = normalized;
                    self.last_report_ns = 0;
                    debug!(
                        "ADPF session reopened (API 33) with {} threads: {:?}",
                        self.tids.len(),
                        self.tids
                    );
                    Ok(())
                } else {
                    debug!(
                        "APerformanceHint_createSession failed while updating {} threads; keeping existing session",
                        normalized.len()
                    );
                    Err(libc::EINVAL)
                }
            }
        }

        /// Emits a rate-limited API 36+ `APerformanceHint_notifyWorkloadIncrease(true, true, "asl-input")`
        /// hint when input wakes the pipeline from idle. No-op on API < 36.
        pub fn notify_input_burst(&mut self, now_ns: u64) {
            let Some(notify) = self.api.notify_workload_increase else {
                return;
            };
            let cooldown_ns = self.preferred_update_rate_ns.max(WORKLOAD_HINT_COOLDOWN_NS);
            if !workload_hint_allowed(self.last_workload_hint_ns, now_ns, cooldown_ns) {
                return;
            }
            self.last_workload_hint_ns = now_ns;
            // SAFETY: `self.session` is live and `c"asl-input"` is a static NUL-terminated UTF-8 string.
            let rc = unsafe { notify(self.session.as_ptr(), true, true, c"asl-input".as_ptr()) };
            if rc != 0 {
                debug!("APerformanceHint_notifyWorkloadIncrease(asl-input) returned rc={rc}");
            }
        }

        /// Reports actual work duration in nanoseconds, rate-limited to `preferred_update_rate_ns`.
        pub fn report_work_duration(&mut self, work_ns: i64, now_ns: u64) {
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
            let rc =
                unsafe { (self.api.report_actual_work_duration)(self.session.as_ptr(), work_ns) };
            if rc != 0 {
                debug!("APerformanceHint_reportActualWorkDuration returned rc={rc}");
            }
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
}

#[cfg(target_os = "android")]
pub use android::AdpfSession;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tids_filters_non_positive_sorts_and_dedups() {
        assert!(normalize_tids(&[]).is_empty());
        assert!(normalize_tids(&[0, -1, i32::MIN]).is_empty());
        assert_eq!(
            normalize_tids(&[42, -5, 10, 42, 0, 17, 10]),
            vec![10, 17, 42]
        );
    }

    #[test]
    fn workload_hint_rate_limit_enforces_cooldown() {
        assert!(workload_hint_allowed(0, 100, WORKLOAD_HINT_COOLDOWN_NS));
        assert!(!workload_hint_allowed(
            1_000_000_000,
            1_249_999_999,
            WORKLOAD_HINT_COOLDOWN_NS
        ));
        assert!(workload_hint_allowed(
            1_000_000_000,
            1_250_000_000,
            WORKLOAD_HINT_COOLDOWN_NS
        ));
    }
}
