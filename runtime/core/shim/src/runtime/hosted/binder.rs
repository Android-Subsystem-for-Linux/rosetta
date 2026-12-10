//! NDK Binder (`libbinder_ndk.so`, API 29) 服务端与 C ABI 构造入口。
//!
//! 传输层与 Parcel 编解码完全由 `IExecutor.aidl` 经 `aidl --lang=ndk --min_sdk_version=29`
//! 生成的 C++ `BnExecutor` 承载；本模块通过 `cxx` 提供类型安全的 Rust 实现，
//! Kotlin `ExecutorRole` 经 JNA 调用 `rosetta_executor_create_binder` 获取 `AIBinder*` 后翻转为 `IBinder`。

use super::{Executor, descriptors};
use crate::bootstrap::Bootstrap;
use prost::Message;
use std::{
    ffi::{CStr, c_char, c_void},
    io,
    path::PathBuf,
    ptr,
    sync::{Arc, Mutex},
};

#[cxx::bridge(namespace = "rosetta::core::shim")]
mod ffi {
    #[repr(i32)]
    enum BinderErrorKind {
        None = 0,
        Security = 1,
        IllegalArgument = 2,
        IllegalState = 3,
    }

    struct BinderOutcome {
        ok: bool,
        error_kind: BinderErrorKind,
        message: String,
    }

    struct AttachOutcome {
        status: BinderOutcome,
        ready: Vec<u8>,
    }

    struct CreateThreadOutcome {
        status: BinderOutcome,
        tid: i32,
    }

    extern "Rust" {
        type EndpointState;

        fn attach(
            &self,
            calling_uid: u32,
            config: &[u8],
            memory_fd: i32,
            control_fd: i32,
            kill_fd: i32,
        ) -> AttachOutcome;

        fn create_thread(
            &self,
            calling_uid: u32,
            sysmsg_id: i64,
            interrupt_fd: i32,
        ) -> CreateThreadOutcome;

        fn start_thread(&self, calling_uid: u32, sysmsg_id: i64) -> BinderOutcome;
    }

    unsafe extern "C++" {
        include!("executor_binder.hpp");

        fn create_executor_binder(state: Box<EndpointState>) -> usize;
    }
}

use ffi::{AttachOutcome, BinderErrorKind, BinderOutcome, CreateThreadOutcome};

impl BinderOutcome {
    fn ok() -> Self {
        Self {
            ok: true,
            error_kind: BinderErrorKind::None,
            message: String::new(),
        }
    }

    fn err(error_kind: BinderErrorKind, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error_kind,
            message: message.into().replace('\0', " "),
        }
    }

    fn from_io_error(error: io::Error) -> Self {
        let kind = match error.kind() {
            io::ErrorKind::InvalidInput => BinderErrorKind::IllegalArgument,
            _ => BinderErrorKind::IllegalState,
        };
        Self::err(kind, format!("shim: {error}"))
    }
}

enum EndpointPhase {
    Idle,
    Attaching,
    Attached(Arc<Executor>),
    Failed,
}

pub(crate) struct EndpointState {
    max_threads: u32,
    trusted_uid: u32,
    cache_directory: PathBuf,
    phase: Mutex<EndpointPhase>,
}

impl EndpointState {
    fn new(max_threads: u32, trusted_uid: u32, cache_directory: PathBuf) -> Self {
        Self {
            max_threads,
            trusted_uid,
            cache_directory,
            phase: Mutex::new(EndpointPhase::Idle),
        }
    }

    fn authorize(&self, calling_uid: u32) -> Result<(), BinderOutcome> {
        if calling_uid != self.trusted_uid {
            return Err(BinderOutcome::err(
                BinderErrorKind::Security,
                format!("unauthorized caller uid {calling_uid}"),
            ));
        }
        Ok(())
    }

    fn parse_sysmsg_id(raw: i64) -> Result<u32, BinderOutcome> {
        u32::try_from(raw).map_err(|_| {
            BinderOutcome::err(
                BinderErrorKind::IllegalArgument,
                format!("sysmsgId out of uint32 range: {raw}"),
            )
        })
    }

    fn executor(&self) -> Result<Arc<Executor>, BinderOutcome> {
        let phase = self.phase.lock().expect("executor endpoint state poisoned");
        match &*phase {
            EndpointPhase::Attached(executor) => Ok(Arc::clone(executor)),
            EndpointPhase::Idle | EndpointPhase::Attaching | EndpointPhase::Failed => {
                Err(BinderOutcome::err(
                    BinderErrorKind::IllegalState,
                    "Executor has not been attached",
                ))
            }
        }
    }

    fn attach(
        &self,
        calling_uid: u32,
        config: &[u8],
        memory_fd: i32,
        control_fd: i32,
        kill_fd: i32,
    ) -> AttachOutcome {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.attach_inner(calling_uid, config, memory_fd, control_fd, kill_fd)
        }));
        match result {
            Ok(Ok(ready)) => AttachOutcome {
                status: BinderOutcome::ok(),
                ready,
            },
            Ok(Err(status)) => AttachOutcome {
                status,
                ready: Vec::new(),
            },
            Err(_) => {
                log::error!("executor binder attach panicked");
                AttachOutcome {
                    status: BinderOutcome::err(
                        BinderErrorKind::IllegalState,
                        "shim: executor attach panicked",
                    ),
                    ready: Vec::new(),
                }
            }
        }
    }

    fn attach_inner(
        &self,
        calling_uid: u32,
        config: &[u8],
        memory_fd: i32,
        control_fd: i32,
        kill_fd: i32,
    ) -> Result<Vec<u8>, BinderOutcome> {
        self.authorize(calling_uid)?;
        let decoded = Bootstrap::decode(config).map_err(|error| {
            BinderOutcome::err(
                BinderErrorKind::IllegalArgument,
                format!("invalid ExecutorBootstrap: {error}"),
            )
        })?;
        if decoded.maximum_threads != self.max_threads {
            return Err(BinderOutcome::err(
                BinderErrorKind::IllegalArgument,
                format!(
                    "maximumThreads mismatch: got {}, expected {}",
                    decoded.maximum_threads, self.max_threads
                ),
            ));
        }

        {
            let mut phase = self.phase.lock().expect("executor endpoint state poisoned");
            match *phase {
                EndpointPhase::Idle => *phase = EndpointPhase::Attaching,
                EndpointPhase::Attaching | EndpointPhase::Attached(_) | EndpointPhase::Failed => {
                    return Err(BinderOutcome::err(
                        BinderErrorKind::IllegalState,
                        "Executor already attached",
                    ));
                }
            }
        }

        let attached = (|| -> io::Result<Arc<Executor>> {
            let memory = descriptors::dup_borrowed(memory_fd)?;
            let control = descriptors::dup_borrowed(control_fd)?;
            let kill = descriptors::dup_borrowed(kill_fd)?;
            Executor::attach(
                config.to_vec(),
                vec![memory, control, kill],
                self.trusted_uid,
                Some(self.cache_directory.clone()),
            )
        })();

        match attached {
            Ok(executor) => {
                let ready = executor.ready();
                let mut phase = self.phase.lock().expect("executor endpoint state poisoned");
                *phase = EndpointPhase::Attached(executor);
                Ok(ready)
            }
            Err(error) => {
                let mut phase = self.phase.lock().expect("executor endpoint state poisoned");
                *phase = EndpointPhase::Failed;
                Err(BinderOutcome::from_io_error(error))
            }
        }
    }

    fn create_thread(
        &self,
        calling_uid: u32,
        sysmsg_id: i64,
        interrupt_fd: i32,
    ) -> CreateThreadOutcome {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<i32, BinderOutcome> {
                self.authorize(calling_uid)?;
                let sysmsg_id = Self::parse_sysmsg_id(sysmsg_id)?;
                let executor = self.executor()?;
                let interrupt = descriptors::dup_borrowed(interrupt_fd)
                    .map_err(BinderOutcome::from_io_error)?;
                executor
                    .create(sysmsg_id, interrupt)
                    .map_err(BinderOutcome::from_io_error)
            },
        ));
        match result {
            Ok(Ok(tid)) => CreateThreadOutcome {
                status: BinderOutcome::ok(),
                tid,
            },
            Ok(Err(status)) => CreateThreadOutcome { status, tid: 0 },
            Err(_) => {
                log::error!("executor binder createThread panicked");
                CreateThreadOutcome {
                    status: BinderOutcome::err(
                        BinderErrorKind::IllegalState,
                        "shim: executor createThread panicked",
                    ),
                    tid: 0,
                }
            }
        }
    }

    fn start_thread(&self, calling_uid: u32, sysmsg_id: i64) -> BinderOutcome {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<(), BinderOutcome> {
                self.authorize(calling_uid)?;
                let sysmsg_id = Self::parse_sysmsg_id(sysmsg_id)?;
                let executor = self.executor()?;
                executor
                    .start(sysmsg_id)
                    .map_err(BinderOutcome::from_io_error)
            },
        ));
        match result {
            Ok(Ok(())) => BinderOutcome::ok(),
            Ok(Err(status)) => status,
            Err(_) => {
                log::error!("executor binder startThread panicked");
                BinderOutcome::err(
                    BinderErrorKind::IllegalState,
                    "shim: executor startThread panicked",
                )
            }
        }
    }
}

/// 由 Kotlin `NdkBinderInterop` 经 JNA 调用。
///
/// 通过 AIDL 生成的 `BnExecutor` 创建 NDK `AIBinder*`，返回拥有 +1 强引用的裸指针；
/// 调用方经 `AIBinder_toJavaBinder` 翻转为 `IBinder` 后释放该强引用。
///
/// # Safety
/// `cache_dir` 必须为非空、以 NUL 结尾的有效 UTF-8 C 字符串指针，且在本次调用返回前保持有效。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rosetta_executor_create_binder(
    max_threads: i32,
    trusted_uid: i32,
    cache_dir: *const c_char,
) -> *mut c_void {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if max_threads <= 0 || trusted_uid < 0 || cache_dir.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: 调用方（JNA String 编组）保证 `cache_dir` 为以 NUL 结尾的有效只读 C 字符串。
        let Ok(cache_dir_str) = unsafe { CStr::from_ptr(cache_dir) }.to_str() else {
            return ptr::null_mut();
        };
        let state = Box::new(EndpointState::new(
            max_threads as u32,
            trusted_uid as u32,
            PathBuf::from(cache_dir_str),
        ));
        ffi::create_executor_binder(state) as *mut c_void
    }));

    result.unwrap_or(ptr::null_mut())
}
