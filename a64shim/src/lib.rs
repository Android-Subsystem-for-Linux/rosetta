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
use prost::Message;
#[cfg(target_os = "android")]
use std::sync::Mutex;

uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// executor 角色对象(IExecutor 的 rust 端)的 uniffi 错误。
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum ShimError {
    #[error("a64shim: {0}")]
    Message(String),
}

/// 原生对象留在 executor 进程。跨进程只传它的 IExecutor Binder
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
        config: Vec<u8>,
        fds: Vec<i32>,
        trusted_uid: u32,
        data_dir: String,
    ) -> Result<std::sync::Arc<Self>, ShimError> {
        let mut attached = EXECUTOR_ATTACHED.lock().expect("执行端引导锁损坏");
        if *attached {
            let _ = runtime::sys::take_fds(fds);
            return Err(ShimError::Message(
                "同一执行进程只能引导一个地址空间".into(),
            ));
        }
        let engine =
            runtime::engine::Engine::attach_hosted(config, fds, trusted_uid, data_dir.into())
                .map_err(|error| ShimError::Message(error.to_string()))?;
        *attached = true;
        Ok(std::sync::Arc::new(Self { engine }))
    }

    pub fn ready(&self) -> Vec<u8> {
        self.engine.ready().encode_to_vec()
    }

    pub fn create_thread(&self, sysmsg_id: u32, interrupt_fd: i32) -> Result<i32, ShimError> {
        let mut fds = runtime::sys::take_fds(vec![interrupt_fd])
            .map_err(|error| ShimError::Message(error.to_string()))?;
        self.engine
            .create_thread(sysmsg_id, fds.pop().expect("interrupt FD"))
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
