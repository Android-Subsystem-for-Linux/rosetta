//! `cxx.rs` bridge over ByteDance ByteHook 1.1.2 (`libbytehook.so`) for partial POSIX file-I/O
//! PLT interception on Android ARM64, with a pure-Rust stub on non-Android hosts for unit testing.

use std::{
    os::fd::OwnedFd,
    sync::{Arc, OnceLock, PoisonError, RwLock},
};

/// Decision returned by a [`PosixFileInterceptor`] for `open*` / `fopen*` calls.
pub enum OpenDecision {
    PassThrough,
    Fd(OwnedFd),
    Err(i32),
}

/// Decision returned by a [`PosixFileInterceptor`] for `stat*` / `fstatat*` calls.
pub enum StatDecision {
    PassThrough,
    Entry { mode: u32, size: u64, ino: u64 },
    Err(i32),
}

/// Decision returned by a [`PosixFileInterceptor`] for `access` / `faccessat` calls.
pub enum AccessDecision {
    PassThrough,
    Ok,
    Err(i32),
}

/// Process-wide callback interface dispatched from ByteHook POSIX file-I/O proxies.
pub trait PosixFileInterceptor: Send + Sync + 'static {
    fn on_open(&self, path: &str, readonly: bool, cloexec: bool, require_dir: bool)
    -> OpenDecision;
    fn on_stat(&self, path: &str) -> StatDecision;
    fn on_access(&self, path: &str, mode: i32) -> AccessDecision;
}

static INTERCEPTOR: OnceLock<RwLock<Option<Arc<dyn PosixFileInterceptor>>>> = OnceLock::new();

fn interceptor_slot() -> &'static RwLock<Option<Arc<dyn PosixFileInterceptor>>> {
    INTERCEPTOR.get_or_init(|| RwLock::new(None))
}

/// Installs or replaces the process-wide POSIX file-I/O interceptor.
pub fn set_interceptor(interceptor: Arc<dyn PosixFileInterceptor>) {
    *interceptor_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(interceptor);
}

/// Clears the process-wide POSIX file-I/O interceptor so any in-flight proxies pass through.
pub fn clear_interceptor() {
    *interceptor_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = None;
}

#[cfg(any(target_os = "android", test))]
fn current_interceptor() -> Option<Arc<dyn PosixFileInterceptor>> {
    interceptor_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Matches a caller shared library path's basename against any configured prefix.
pub fn caller_path_matches_prefix(caller_path: &str, prefixes: &[String]) -> bool {
    let basename = caller_path.rsplit('/').next().unwrap_or(caller_path);
    prefixes
        .iter()
        .any(|prefix| !prefix.is_empty() && basename.starts_with(prefix.as_str()))
}

/// Parses a POSIX `fopen` mode string into `(valid_readonly, cloexec)`.
///
/// Only modes starting with `'r'` and containing none of `'+'`, `'w'`, or `'a'` are read-only;
/// `'e'` requests `O_CLOEXEC` / `MFD_CLOEXEC`.
#[cfg(any(target_os = "android", test))]
fn parse_fopen_mode(mode: &[u8]) -> (bool, bool) {
    let Some((&b'r', rest)) = mode.split_first() else {
        return (false, false);
    };
    let mut cloexec = false;
    for &byte in rest {
        if matches!(byte, b'+' | b'w' | b'a') {
            return (false, false);
        }
        if byte == b'e' {
            cloexec = true;
        }
    }
    (true, cloexec)
}

#[cfg(target_os = "android")]
mod android {
    use std::os::fd::IntoRawFd;

    use cxx::UniquePtr;

    use crate::{AccessDecision, OpenDecision, StatDecision, current_interceptor};

    mod bridge {
        use super::{rust_on_access, rust_on_fopen, rust_on_open, rust_on_stat};

        #[cxx::bridge(namespace = "asl::bhook")]
        pub(super) mod ffi {
            #[repr(u8)]
            enum ActionKind {
                PassThrough = 0,
                Ok = 1,
                Fd = 2,
                Error = 3,
            }

            struct OpenOutcome {
                kind: ActionKind,
                fd: i32,
                err_no: i32,
            }

            struct StatOutcome {
                kind: ActionKind,
                mode: u32,
                size: u64,
                ino: u64,
                err_no: i32,
            }

            struct AccessOutcome {
                kind: ActionKind,
                err_no: i32,
            }

            struct InstallOutcome {
                ok: bool,
                error: String,
                hooks: UniquePtr<HookSet>,
            }

            extern "Rust" {
                fn rust_on_fopen(path_bytes: &[u8], mode_bytes: &[u8]) -> OpenOutcome;
                fn rust_on_open(
                    path_bytes: &[u8],
                    readonly: bool,
                    cloexec: bool,
                    require_dir: bool,
                ) -> OpenOutcome;
                fn rust_on_stat(path_bytes: &[u8]) -> StatOutcome;
                fn rust_on_access(path_bytes: &[u8], mode: i32) -> AccessOutcome;
            }

            unsafe extern "C++" {
                include!("bridge.hpp");

                type HookSet;

                fn install_partial_posix_io_hooks(caller_prefixes: &[&str]) -> InstallOutcome;
            }
        }
    }

    use bridge::ffi;

    fn rust_on_fopen(path_bytes: &[u8], mode_bytes: &[u8]) -> ffi::OpenOutcome {
        let (readonly, cloexec) = crate::parse_fopen_mode(mode_bytes);
        rust_on_open(path_bytes, readonly, cloexec, false)
    }

    fn rust_on_open(
        path_bytes: &[u8],
        readonly: bool,
        cloexec: bool,
        require_dir: bool,
    ) -> ffi::OpenOutcome {
        let Ok(path) = std::str::from_utf8(path_bytes) else {
            return ffi::OpenOutcome {
                kind: ffi::ActionKind::PassThrough,
                fd: -1,
                err_no: 0,
            };
        };
        let Some(interceptor) = current_interceptor() else {
            return ffi::OpenOutcome {
                kind: ffi::ActionKind::PassThrough,
                fd: -1,
                err_no: 0,
            };
        };
        match interceptor.on_open(path, readonly, cloexec, require_dir) {
            OpenDecision::PassThrough => ffi::OpenOutcome {
                kind: ffi::ActionKind::PassThrough,
                fd: -1,
                err_no: 0,
            },
            OpenDecision::Fd(fd) => ffi::OpenOutcome {
                kind: ffi::ActionKind::Fd,
                fd: fd.into_raw_fd(),
                err_no: 0,
            },
            OpenDecision::Err(err_no) => ffi::OpenOutcome {
                kind: ffi::ActionKind::Error,
                fd: -1,
                err_no,
            },
        }
    }

    fn rust_on_stat(path_bytes: &[u8]) -> ffi::StatOutcome {
        let Ok(path) = std::str::from_utf8(path_bytes) else {
            return ffi::StatOutcome {
                kind: ffi::ActionKind::PassThrough,
                mode: 0,
                size: 0,
                ino: 0,
                err_no: 0,
            };
        };
        let Some(interceptor) = current_interceptor() else {
            return ffi::StatOutcome {
                kind: ffi::ActionKind::PassThrough,
                mode: 0,
                size: 0,
                ino: 0,
                err_no: 0,
            };
        };
        match interceptor.on_stat(path) {
            StatDecision::PassThrough => ffi::StatOutcome {
                kind: ffi::ActionKind::PassThrough,
                mode: 0,
                size: 0,
                ino: 0,
                err_no: 0,
            },
            StatDecision::Entry { mode, size, ino } => ffi::StatOutcome {
                kind: ffi::ActionKind::Ok,
                mode,
                size,
                ino,
                err_no: 0,
            },
            StatDecision::Err(err_no) => ffi::StatOutcome {
                kind: ffi::ActionKind::Error,
                mode: 0,
                size: 0,
                ino: 0,
                err_no,
            },
        }
    }

    fn rust_on_access(path_bytes: &[u8], mode: i32) -> ffi::AccessOutcome {
        let Ok(path) = std::str::from_utf8(path_bytes) else {
            return ffi::AccessOutcome {
                kind: ffi::ActionKind::PassThrough,
                err_no: 0,
            };
        };
        let Some(interceptor) = current_interceptor() else {
            return ffi::AccessOutcome {
                kind: ffi::ActionKind::PassThrough,
                err_no: 0,
            };
        };
        match interceptor.on_access(path, mode) {
            AccessDecision::PassThrough => ffi::AccessOutcome {
                kind: ffi::ActionKind::PassThrough,
                err_no: 0,
            },
            AccessDecision::Ok => ffi::AccessOutcome {
                kind: ffi::ActionKind::Ok,
                err_no: 0,
            },
            AccessDecision::Err(err_no) => ffi::AccessOutcome {
                kind: ffi::ActionKind::Error,
                err_no,
            },
        }
    }

    /// RAII handle owning a set of 14 partial POSIX file-I/O ByteHook stubs.
    /// Dropping the handle unhooks every stub before freeing its caller allow-filter table.
    pub struct HookHandle {
        _inner: UniquePtr<ffi::HookSet>,
    }

    // SAFETY: `HookSet` holds only immutable caller prefixes and `bytehook_stub_t` pointers
    // unhooked once on drop (`bytehook_unhook` is thread-safe in ByteHook).
    unsafe impl Send for HookHandle {}
    // SAFETY: `HookHandle` exposes no interior mutation; destruction requires unique ownership.
    unsafe impl Sync for HookHandle {}

    pub fn hook_partial_posix_io(caller_lib_prefixes: &[String]) -> Result<HookHandle, String> {
        if caller_lib_prefixes.is_empty() || caller_lib_prefixes.iter().any(String::is_empty) {
            return Err(
                "caller_lib_prefixes must be non-empty and contain no empty strings".into(),
            );
        }
        let refs: Vec<&str> = caller_lib_prefixes.iter().map(String::as_str).collect();
        let outcome = ffi::install_partial_posix_io_hooks(&refs);
        if !outcome.ok || outcome.hooks.is_null() {
            return Err(outcome.error);
        }
        Ok(HookHandle {
            _inner: outcome.hooks,
        })
    }
}

#[cfg(not(target_os = "android"))]
mod host_stub {
    /// Host no-op stand-in for Android ByteHook handles so downstream crates compile and test on
    /// macOS and Linux.
    pub struct HookHandle;

    pub fn hook_partial_posix_io(caller_lib_prefixes: &[String]) -> Result<HookHandle, String> {
        if caller_lib_prefixes.is_empty() || caller_lib_prefixes.iter().any(String::is_empty) {
            return Err(
                "caller_lib_prefixes must be non-empty and contain no empty strings".into(),
            );
        }
        Ok(HookHandle)
    }
}

#[cfg(target_os = "android")]
pub use android::{HookHandle, hook_partial_posix_io};

#[cfg(not(target_os = "android"))]
pub use host_stub::{HookHandle, hook_partial_posix_io};

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyInterceptor;

    impl PosixFileInterceptor for DummyInterceptor {
        fn on_open(
            &self,
            _path: &str,
            _readonly: bool,
            _cloexec: bool,
            _require_dir: bool,
        ) -> OpenDecision {
            OpenDecision::PassThrough
        }

        fn on_stat(&self, _path: &str) -> StatDecision {
            StatDecision::PassThrough
        }

        fn on_access(&self, _path: &str, _mode: i32) -> AccessDecision {
            AccessDecision::PassThrough
        }
    }

    #[test]
    fn caller_prefix_matches_basename_only() {
        let prefixes = vec![
            "libcdsprpc.so".to_owned(),
            "libfastrpc".to_owned(),
            "libQnn".to_owned(),
        ];
        assert!(caller_path_matches_prefix(
            "/vendor/lib64/libcdsprpc.so",
            &prefixes
        ));
        assert!(caller_path_matches_prefix(
            "/data/app/base.apk!/lib/arm64-v8a/libQnnHtpV68Stub.so",
            &prefixes
        ));
        assert!(caller_path_matches_prefix(
            "/vendor/lib64/libfastrpc_core.so",
            &prefixes
        ));
        assert!(!caller_path_matches_prefix(
            "/vendor/lib64/libQnn/other.so",
            &prefixes
        ));
        assert!(!caller_path_matches_prefix(
            "/data/app/libasl.inference.so",
            &prefixes
        ));
    }

    #[test]
    fn host_stub_validates_prefixes_and_interceptor_slot() {
        assert!(hook_partial_posix_io(&[]).is_err());
        assert!(hook_partial_posix_io(&[String::new()]).is_err());
        let _handle = hook_partial_posix_io(&["libcdsprpc.so".to_owned()]).unwrap();
        set_interceptor(Arc::new(DummyInterceptor));
        assert!(current_interceptor().is_some());
        clear_interceptor();
        assert!(current_interceptor().is_none());
    }

    #[test]
    fn parse_fopen_mode_classifies_readonly_and_cloexec() {
        assert_eq!(parse_fopen_mode(b"r"), (true, false));
        assert_eq!(parse_fopen_mode(b"rb"), (true, false));
        assert_eq!(parse_fopen_mode(b"re"), (true, true));
        assert_eq!(parse_fopen_mode(b"rbe"), (true, true));
        assert_eq!(parse_fopen_mode(b"reb"), (true, true));
        assert_eq!(parse_fopen_mode(b""), (false, false));
        assert_eq!(parse_fopen_mode(b"r+"), (false, false));
        assert_eq!(parse_fopen_mode(b"rb+"), (false, false));
        assert_eq!(parse_fopen_mode(b"re+"), (false, false));
        assert_eq!(parse_fopen_mode(b"rw"), (false, false));
        assert_eq!(parse_fopen_mode(b"ra"), (false, false));
        assert_eq!(parse_fopen_mode(b"w"), (false, false));
        assert_eq!(parse_fopen_mode(b"wb"), (false, false));
        assert_eq!(parse_fopen_mode(b"a"), (false, false));
        assert_eq!(parse_fopen_mode(b"ae"), (false, false));
    }
}
