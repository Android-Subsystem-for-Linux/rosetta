//! 一次 Hosted 附着的生命周期；外部对象拥有线程，线程只持有执行状态。
mod attach;
mod code;
mod descriptors;
mod layout;
mod native;
mod shutdown;
mod state;

use super::{KillReceiver, Wake};
use crate::bootstrap::Ready;
use prost::Message;
use state::State;
use std::{
    collections::BTreeMap,
    io,
    os::fd::OwnedFd,
    sync::{Arc, Mutex, mpsc::SyncSender},
    thread::JoinHandle,
};

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum Error {
    #[error("shim: {0}")]
    Runtime(String),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Runtime(error.to_string())
    }
}

/// Android workers share a local process title implementation with the fixed roles.
#[uniffi::export(rust, foreign)]
pub trait ProcessNameSetter: Send + Sync {
    fn set_process_name(&self, name: Vec<u8>) -> bool;
}

#[derive(uniffi::Object)]
pub struct Executor {
    state: Arc<State>,
    ready: Ready,
    threads: Mutex<BTreeMap<u32, NativeThread>>,
    services: Mutex<Vec<JoinHandle<io::Result<()>>>>,
    control_cancel: OwnedFd,
    close_serial: Mutex<()>,
    _kill: KillReceiver,
}

struct NativeThread {
    start: Option<SyncSender<Start>>,
    join: JoinHandle<io::Result<()>>,
    // 保留到真正 join；提前关闭会把正常停止变成 receiver EOF。
    _wake: Arc<Wake>,
}

struct Start {
    reply: SyncSender<io::Result<()>>,
}

#[uniffi::export]
impl Executor {
    #[uniffi::constructor]
    pub fn new(
        config: Vec<u8>,
        fds: Vec<i32>,
        trusted_uid: u32,
        cache_directory: Option<String>,
        process_name: Option<Arc<dyn ProcessNameSetter>>,
    ) -> Result<Arc<Self>, Error> {
        Self::attach(
            config,
            descriptors::take(fds)?,
            trusted_uid,
            cache_directory.map(Into::into),
            process_name,
        )
        .map_err(Into::into)
    }

    pub fn ready(&self) -> Vec<u8> {
        self.ready.encode_to_vec()
    }

    pub fn create_thread(&self, sysmsg_id: u32, interrupt_fd: i32) -> Result<i32, Error> {
        let interrupt = descriptors::take(vec![interrupt_fd])?
            .pop()
            .expect("one FD");
        self.create(sysmsg_id, interrupt).map_err(Into::into)
    }

    pub fn start_thread(&self, sysmsg_id: u32) -> Result<(), Error> {
        self.start(sysmsg_id).map_err(Into::into)
    }
}

impl State {
    /// 固定角色的基础设施失效须使 Sentry 收到真正的进程死亡，不能留假活线程。
    fn service(self: &Arc<Self>, operation: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)) {
            Ok(Ok(())) if self.control.is_stopping() => Ok(()),
            Ok(result) => {
                log::error!("hosted service ended unexpectedly: {result:?}");
                std::process::abort()
            }
            Err(_) => {
                log::error!("hosted service panicked");
                std::process::abort()
            }
        }
    }
}
