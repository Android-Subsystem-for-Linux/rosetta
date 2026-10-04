//! Linux 客体执行端:纯 Rust DBT 与上游 systrap 共享协议。
#![deny(unsafe_code)]

pub mod abi;
pub mod arena;
pub mod binding;
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub mod cbinding;
pub mod isa;
pub mod runtime;
pub mod translate;
#[cfg(target_os = "android")]
use std::sync::Mutex;

uniffi::setup_scaffolding!();

/// executor 角色对象(ISandbox 的 rust 端)的 uniffi 错误。
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum ShimError {
    #[error("a64shim: {0}")]
    Message(String),
}

/// 宿主只交付缓存 FD。回调实现留在 Kotlin,跨进程传 Supervisor Binder。
#[uniffi::export(with_foreign)]
pub trait CacheHost: Send + Sync {
    fn open_cache_read(&self, key: CacheReference) -> i32;
    fn open_cache_write(&self, key: CacheReference) -> i32;
}

#[derive(Clone, uniffi::Record)]
pub struct CacheReference {
    pub translator: String,
    pub configuration: String,
    pub source: String,
    pub page_offset: u16,
}

/// 原生对象留在 executor 进程。跨进程只传它的 ISandbox Binder
/// 代理,不会将 Rust 指针或堆对象编组到其他进程。
#[derive(uniffi::Object)]
#[cfg(target_os = "android")]
pub struct Executor {
    engine: std::sync::Arc<runtime::engine::Engine>,
}

#[cfg(target_os = "android")]
static EXECUTOR_ATTACHED: Mutex<bool> = Mutex::new(false);

#[uniffi::export]
#[cfg(target_os = "android")]
impl Executor {
    #[uniffi::constructor]
    pub fn new(
        config: runtime::bootstrap::Bootstrap,
        fds: Vec<i32>,
        trusted_uid: u32,
        cache_host: std::sync::Arc<dyn CacheHost>,
    ) -> Result<std::sync::Arc<Self>, ShimError> {
        let mut attached = EXECUTOR_ATTACHED.lock().expect("执行端引导锁损坏");
        if *attached {
            let _ = runtime::sys::take_fds(fds);
            return Err(ShimError::Message(
                "同一执行进程只能引导一个地址空间".into(),
            ));
        }
        let engine = runtime::engine::Engine::attach_hosted(config, fds, trusted_uid, cache_host)
            .map_err(|error| ShimError::Message(error.to_string()))?;
        *attached = true;
        Ok(std::sync::Arc::new(Self { engine }))
    }

    pub fn ready(&self) -> runtime::bootstrap::Ready {
        self.engine.ready()
    }

    pub fn create_thread(&self, sysmsg_id: u32) -> Result<i32, ShimError> {
        self.engine
            .create_thread(sysmsg_id)
            .map_err(|error| ShimError::Message(error.to_string()))
    }

    pub fn start_thread(&self, sysmsg_id: u32) -> Result<(), ShimError> {
        self.engine
            .start_thread(sysmsg_id)
            .map_err(|error| ShimError::Message(error.to_string()))
    }

    pub fn stop(&self) {
        self.engine.stop();
    }
}
