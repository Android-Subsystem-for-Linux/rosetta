//! Optional Android API 33+ ADPF (`APerformanceHintManager`) session wrapper.
//!
//! Resolves `APerformanceHint_*` dynamically from `libandroid.so` via `dlsym` and degrades cleanly
//! to `None` on Android API < 33 or devices whose PowerHAL does not advertise hint sessions.

use std::ptr::NonNull;
use std::sync::OnceLock;

use log::{debug, info};

use crate::dl::{libandroid_handle, load_sym};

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
        // SAFETY: Function signatures match Android NDK `<android/performance_hint.h>` (API 33+).
        unsafe {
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
        }
    })
    .as_ref()
}

/// Owned Android ADPF `APerformanceHintSession` bound to a single in-process worker thread.
pub struct AdpfSession {
    api: &'static AdpfApi,
    session: NonNull<APerformanceHintSession>,
    preferred_update_rate_ns: u64,
    last_report_ns: u64,
}

impl AdpfSession {
    /// Opens an ADPF performance hint session for `tid` with the given target duration.
    /// Returns `None` on API < 33, unsupported PowerHALs, or invalid arguments.
    pub fn try_open(tid: i32, target_duration_ns: i64) -> Option<Self> {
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
            "ADPF session opened for tid={tid} target={}us preferred_rate={}us",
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

    /// Updates the session's target work duration in nanoseconds.
    pub fn update_target_duration(&mut self, target_duration_ns: i64) {
        if target_duration_ns <= 0 {
            return;
        }
        // SAFETY: `self.session` is owned and live until `Drop`.
        let _ = unsafe {
            (self.api.update_target_work_duration)(self.session.as_ptr(), target_duration_ns)
        };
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
        let _ = unsafe { (self.api.report_actual_work_duration)(self.session.as_ptr(), work_ns) };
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
