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

use super::{KillReceiver, Wake, files};
use crate::bootstrap::Ready;
use prost::Message;
use state::State;
use std::{
    collections::BTreeMap,
    io,
    os::fd::OwnedFd,
    sync::{Arc, Mutex, atomic::Ordering},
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

/// 一次成功 `attach` 的输出：除执行器本身外，两个 procfs FD 交由对端接管后由调用方立即释放本地副本。
pub struct Attached {
    pub executor: Arc<Executor>,
    pub proc_fd_dir: OwnedFd,
    pub proc_limits_file: OwnedFd,
}

pub struct Executor {
    state: Arc<State>,
    ready: Ready,
    threads: Mutex<BTreeMap<u32, NativeThread>>,
    services: Mutex<Vec<JoinHandle<io::Result<()>>>>,
    close_serial: Mutex<()>,
    _kill: KillReceiver,
}

struct NativeThread {
    tid: i32,
    join: JoinHandle<io::Result<()>>,
    // 保留到真正 join；提前关闭会把正常停止变成 receiver EOF。
    _wake: Arc<Wake>,
}

impl Executor {
    pub fn open(
        config: &[u8],
        memory_fd: i32,
        kill_fd: i32,
        cache_directory: Option<String>,
    ) -> Result<Attached, Error> {
        let mut owned = descriptors::take(vec![memory_fd, kill_fd])?;
        let kill = owned.pop().expect("kill FD");
        let memory = owned.pop().expect("memory FD");
        Self::attach(config, memory, kill, cache_directory.map(Into::into)).map_err(Into::into)
    }

    pub fn ready(&self) -> Vec<u8> {
        self.ready.encode_to_vec()
    }

    pub fn create_thread(&self, thread_id: u32, interrupt_fd: i32) -> Result<i32, Error> {
        let interrupt = descriptors::take(vec![interrupt_fd])?
            .pop()
            .expect("one FD");
        self.create(thread_id, interrupt).map_err(Into::into)
    }

    pub fn files_updated(&self, update: files::Update) -> Result<u64, files::UpdateError> {
        self.state.files.updated(update)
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

    pub fn set_process_priority(&self, target_nice: i32) -> io::Result<()> {
        self.state
            .config
            .validate_process_priority(target_nice)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let threads = self.threads.lock().expect("native handles poisoned");
        self.state
            .current_nice
            .store(target_nice, Ordering::Release);
        for (&id, native) in &*threads {
            apply_thread_nice(id, native.tid, target_nice);
        }
        Ok(())
    }
}

pub(super) fn apply_thread_nice(id: u32, tid: i32, target_nice: i32) {
    if tid <= 0 {
        return;
    }
    // SAFETY: `PRIO_PROCESS` 配合同进程存活线程 TID 仅修改该执行线程的 Linux nice 值。
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, target_nice) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ESRCH) => {}
            Some(libc::EPERM | libc::EACCES) => {
                // 非 Zygote 独立测试进程在 RLIMIT_NICE=0 下回升 nice 会返回 EPERM，记日志不终止执行端。
                log::warn!("native thread id={id} tid={tid} nice={target_nice} unchanged: {error}");
            }
            _ => {
                log::warn!("setpriority(id={id}, tid={tid}, nice={target_nice}) failed: {error}");
            }
        }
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
