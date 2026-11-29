mod execution;
mod mapping;
mod run;
mod source;
mod synchronization;

use super::code::{Code, Translator};
use crate::{
    bootstrap::Bootstrap,
    runtime::{
        Admissions, RunControl, Wake, files::Table, memory::AddressSpace, queue::Queue,
        syscall::Message,
    },
    target::Target,
};
use std::{
    io,
    sync::{Arc, Mutex, OnceLock, Weak},
};

pub(super) struct State {
    pub config: Bootstrap,
    pub space: Mutex<AddressSpace>,
    pub message: Message,
    pub queue: OnceLock<Queue>,
    pub files: Arc<Table>,
    pub control: RunControl,
    pub code: Mutex<Code>,
    /// 已准入产物的无锁入口：syscall 与故障后的重新入场大多落在这里，不与编译争 Code 锁。
    admissions: Admissions,
    translator: Translator,
    writebacks: Mutex<execution::Writebacks>,
    instruction_line: u64,
    /// guest 窗口的起点；窗口在地址空间存续期间不移动。
    window_base: u64,
    /// guest 窗口的字节数，入场前写入 Frame，供 gate 限定公开执行状态的访问。
    window_size: u64,
    // 只用于唤醒；生命周期强引用归 Executor 的实际线程句柄。
    pub wakes: Mutex<Vec<Weak<Wake>>>,
}

impl State {
    pub(super) fn new(
        config: Bootstrap,
        space: AddressSpace,
        message: Message,
        files: Arc<Table>,
        target: Target,
        cache_directory: Option<std::path::PathBuf>,
    ) -> io::Result<Self> {
        let window_base = space.window_base()?;
        let window_size = space.capacity()?;
        let code = Code::new(target, Code::ARENA_BYTES, cache_directory)?;
        Ok(Self {
            config,
            space: Mutex::new(space),
            message,
            queue: OnceLock::new(),
            files,
            control: RunControl::default(),
            admissions: code.admissions(),
            translator: code.translator(),
            code: Mutex::new(code),
            writebacks: Mutex::default(),
            instruction_line: Self::cache_geometry()?,
            window_base,
            window_size,
            wakes: Mutex::new(Vec::new()),
        })
    }

    pub(super) fn notify(&self) -> io::Result<()> {
        let mut wakes = self.wakes.lock().expect("native wake list poisoned");
        wakes.retain(|wake| wake.strong_count() != 0);
        for wake in wakes.iter().filter_map(Weak::upgrade) {
            let result = loop {
                match wake.notify() {
                    Err(error) if error.raw_os_error() == Some(libc::EINTR) => continue,
                    result => break result,
                }
            };
            match result {
                Ok(()) => (),
                // EAGAIN 表示通知已积压；EPIPE 表示原 receiver 已退出。receiver
                // 带着未读通知关闭时，Linux 对下一次 send 先报一次 ECONNRESET。
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::EAGAIN | libc::EPIPE | libc::ECONNRESET)
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
