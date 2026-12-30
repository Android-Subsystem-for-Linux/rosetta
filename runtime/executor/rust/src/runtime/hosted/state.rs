mod execution;
mod mapping;
mod run;
mod source;
mod synchronization;

#[cfg(test)]
pub(super) use source::{Entry, SingleStepArtifact};

use super::code::{Code, Translator};
use crate::{
    bootstrap::Bootstrap,
    runtime::{
        Admissions, RunControl, Wake, files::Table, memory::AddressSpace, protocol::ProtocolRegion,
    },
    target::Target,
};
use std::{
    io,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicI32, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
};

const MAX_SENTRY_WRITE_SLOTS: usize = crate::runtime::abi::MAX_CONTEXT_SLOTS as usize;

pub(super) struct State {
    pub config: Bootstrap,
    // `protocol` 仅借用 `space` 固定的协议页，声明顺序必须早于 `space` 以保证先释放 `protocol`。
    pub protocol: ProtocolRegion,
    pub space: Mutex<AddressSpace>,
    pub files: Arc<Table>,
    pub control: RunControl,
    pub code: Mutex<Code>,
    /// 已准入产物的无锁入口：syscall 与故障后的重新入场大多落在这里，不与编译争 Code 锁。
    admissions: Admissions,
    translator: Translator,
    writebacks: Mutex<execution::Writebacks>,
    /// 按 Context ID 无锁记录 Sentry 代写缓冲区间 `(start, end)`：`end == 0` 表示无待核对，
    /// `(0, u64::MAX)` 表示多缓冲全扫。
    sentry_writes: Box<[[AtomicU64; 2]; MAX_SENTRY_WRITE_SLOTS]>,
    /// 与 `AddressSpace.watched.len()` 同步的原子计数，无监视页时零锁跳过 `sentry_writes`。
    watched_count: Arc<AtomicUsize>,
    /// 当前地址空间执行映像声明的 x64→A64 直通系统调用映射表（0 表示不直通，非零为 `a64_nr + 1`）。
    syscall_map: [AtomicU16; asl_abi_shim::EXECUTION_SYSCALL_SLOTS],
    /// 当前地址空间执行映像授权的 ISA 位掩码（`EXECUTION_ISA_X64` | `EXECUTION_ISA_X86`）。
    execution_isa: AtomicU32,
    /// 当前地址空间执行映像配置的原生代码位图地址；0 表示禁用。
    native_code_bitmap: AtomicU64,
    /// 当前地址空间执行映像配置的原生代码位图有效排他 VA 上界（已按 `window_size` 钳位）。
    native_code_va_limit: AtomicU64,
    /// 与 `Code.x64_features` 共享的只读特性位图，无锁传入 `Frame.x64_features`。
    x64_features: Arc<AtomicU32>,
    instruction_line: u64,
    /// guest 窗口的起点；窗口在地址空间存续期间不移动。
    window_base: u64,
    /// guest 窗口的字节数，入场前写入 Frame，供 interwork 与 Soft-MMU 校验边界。
    window_size: u64,
    /// 16 KiB 子页模式平坦 4 KiB PTE 表基址；4 KiB 宿主为 0。
    page_table_base: u64,
    /// 16 KiB 子页模式别名池虚拟地址区间；4 KiB 宿主为 `None`。
    alias_pool_range: Option<std::ops::Range<u64>>,
    // 只用于唤醒；生命周期强引用归 Executor 的实际线程句柄。
    pub wakes: Mutex<Vec<Weak<Wake>>>,
    /// 当前目标宿主 nice，初值为 `config.base_nice()`，新建 `a64-exec-*` 线程时直接继承。
    pub current_nice: AtomicI32,
}

impl State {
    pub(super) fn new(
        config: Bootstrap,
        space: AddressSpace,
        protocol: ProtocolRegion,
        files: Arc<Table>,
        target: Target,
        cache_directory: Option<std::path::PathBuf>,
    ) -> io::Result<Self> {
        let window_base = space.window_base()?;
        let window_size = space.capacity()?;
        let page_table_base = space.page_table_base();
        let alias_pool_range = space.alias_pool_range();
        let subpage_mode = space.is_subpage_mode();
        if subpage_mode {
            // 16 KiB 宿主上 A64/x64 原子软同步均可能触发 `AtomicBegin`，启动前即全局启用读槽同步。
            crate::runtime::atomic_sync::enable();
        }
        let watched_count = space.watched_count();
        let code =
            Code::new_with_subpage(target, Code::ARENA_BYTES, cache_directory, subpage_mode)?;
        let x64_features = code.x64_features();
        let sentry_writes = (0..MAX_SENTRY_WRITE_SLOTS)
            .map(|_| [AtomicU64::new(0), AtomicU64::new(0)])
            .collect::<Vec<_>>()
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact slot count"));
        let initial_nice = config.base_nice();
        Ok(Self {
            config,
            protocol,
            space: Mutex::new(space),
            files,
            control: RunControl::default(),
            admissions: code.admissions(),
            translator: code.translator(),
            code: Mutex::new(code),
            writebacks: Mutex::default(),
            sentry_writes,
            watched_count,
            syscall_map: [const { AtomicU16::new(asl_abi_shim::EXECUTION_SYSCALL_NONE) };
                asl_abi_shim::EXECUTION_SYSCALL_SLOTS],
            execution_isa: AtomicU32::new(0),
            native_code_bitmap: AtomicU64::new(0),
            native_code_va_limit: AtomicU64::new(0),
            x64_features,
            instruction_line: Self::cache_geometry()?,
            window_base,
            window_size,
            page_table_base,
            alias_pool_range,
            wakes: Mutex::new(Vec::new()),
            current_nice: AtomicI32::new(initial_nice),
        })
    }

    pub(super) fn set_syscall_map(&self, map: &[u16; asl_abi_shim::EXECUTION_SYSCALL_SLOTS]) {
        for (slot, &value) in self.syscall_map.iter().zip(map) {
            slot.store(value, Ordering::Relaxed);
        }
        std::sync::atomic::fence(Ordering::Release);
    }

    pub(super) fn set_execution_isa(&self, isa: u32) {
        self.execution_isa.store(isa, Ordering::Release);
    }

    pub(super) fn set_native_code_config(&self, bitmap: u64, va_limit: u64) {
        let effective_limit = if bitmap == 0 {
            0
        } else if va_limit != 0 {
            va_limit.min(self.window_size)
        } else {
            self.window_size
        };
        // 先发布上界再发布位图地址：热路径先查 bitmap!=0 再读 va_limit，Release/Acquire 保证可见性。
        self.native_code_va_limit
            .store(effective_limit, Ordering::Release);
        self.native_code_bitmap.store(bitmap, Ordering::Release);
    }

    pub(super) fn clear_syscall_map(&self) {
        for slot in &self.syscall_map {
            slot.store(asl_abi_shim::EXECUTION_SYSCALL_NONE, Ordering::Relaxed);
        }
        self.execution_isa.store(0, Ordering::Release);
        self.native_code_bitmap.store(0, Ordering::Release);
        self.native_code_va_limit.store(0, Ordering::Release);
    }

    pub(super) fn notify(&self) -> io::Result<()> {
        let mut wakes = self.wakes.lock().expect("native wake list poisoned");
        wakes.retain(|wake| wake.strong_count() != 0);
        for wake in wakes.iter().filter_map(Weak::upgrade) {
            let result = loop {
                match wake.notify() {
                    Err(error) if error.raw_os_error() == Some(libc::EINTR) => {}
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
