//! 一次 Hosted 附着的生命周期；外部对象拥有线程，线程只持有执行状态。
mod attach;
#[cfg(target_os = "android")]
mod binder;
mod code;
mod descriptors;
mod native;
mod shutdown;
mod state;
pub(crate) mod title;

use super::{
    KillReceiver, Wake, files,
    pressure::{PressureSink, PressureWake},
};
use crate::bootstrap::Ready;
use prost::Message;
use state::State;
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, mpsc::SyncSender},
    thread::JoinHandle,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("shim: {0}")]
    Runtime(String),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Runtime(error.to_string())
    }
}

pub struct Executor {
    state: Arc<State>,
    ready: Ready,
    threads: Mutex<BTreeMap<u32, NativeThread>>,
    services: Mutex<Vec<JoinHandle<io::Result<()>>>>,
    pressure_wake: Arc<PressureWake>,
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

impl Executor {
    pub fn new(
        config: &[u8],
        memory_fd: i32,
        kill_fd: i32,
        pressure_sink: Arc<dyn PressureSink>,
        cache_directory: Option<String>,
    ) -> Result<Arc<Self>, Error> {
        let mut owned = descriptors::take(vec![memory_fd, kill_fd])?;
        let kill = owned.pop().expect("kill FD");
        let memory = owned.pop().expect("memory FD");
        Self::attach(
            config,
            memory,
            kill,
            pressure_sink,
            cache_directory.map(Into::into),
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

    pub fn files_updated(&self, update: files::Update) -> Result<u64, files::UpdateError> {
        let resources_changed = !update.descriptors.is_empty() || !update.retired.is_empty();
        let revision = self.state.files.updated(update)?;
        if resources_changed {
            self.pressure_wake.changed();
        }
        Ok(revision)
    }

    pub fn set_process_name(&self, name: &[u8]) -> io::Result<()> {
        if name.len() > title::COMM_LIMIT || name.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid Linux comm length={}", name.len()),
            ));
        }
        title::set(name)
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
