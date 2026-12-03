//! 原生执行、映射与指令缓存维护；本模块是新引擎唯一的 unsafe 边界。

#[cfg(test)]
use crate::{backend::Artifact, ir::ExitKind, state::Frame};
#[cfg(test)]
use std::io;
use std::sync::Arc;

use crate::{source::Isa, target::Target};
use arena::{Admissions, Mapping};

mod arena;
mod asm;
mod atomic_sync;
mod cache;
pub mod context;
pub mod control;
mod execution;
pub mod files;
pub mod filter;
mod gate;
pub mod hosted;
pub mod memory;
pub(crate) mod native;
pub mod queue;
mod run_control;
mod shared;
mod signal;
pub mod syscall;

// 只读生成的共享布局含尚未接入的 sysmsg/queue 常量，不手写第二份字段。
#[allow(dead_code)]
pub(crate) mod abi {
    include!(concat!(env!("OUT_DIR"), "/hosted_arm64.rs"));

    /// systrap 的 syscallThreadMessageSize：Sentry 与 stub 消息各占一页。上游为运行时
    /// 页大小改成了变量，生成器无法导出，这里按同一定义派生。
    pub const SYSTRAP_SYSCALL_THREAD_MESSAGE_SIZE: i64 = 2 * SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET;
}
pub use arena::Arena;
pub(super) use cache::Cache;
pub use execution::{ExecutionThread, Stop};
pub use native::JumpTables;
pub use run_control::{ExecutionPermit, RunControl, Suspension};
pub use signal::pipe::KillReceiver;
pub use signal::wake::Wake;
pub use signal::{Fault, SignalInfo};

/// 强制回收当前线程的 mimalloc 堆页并向内核归还空闲段。
/// mimalloc v3 的 `mi_collect` 只作用于调用线程的 `theap`，因此回收代码区后
/// 需要由释放线程和唤醒后的执行线程各自调用。
pub(in crate::runtime) fn purge_thread_heap() {
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    // SAFETY: 全局分配器固定为 mimalloc，mi_collect 对任意线程均安全可重入。
    unsafe { mi_collect(true) };
}

/// 罕见的产物元数据：多段源码、折叠数据读取、缺边、原子续点与执行映像入口。
/// 绝大多数块五项全空，收进单个 Option<Box<_>> 避免每块内联上百字节空字段。
struct RareMetadata {
    extra_segments: Box<[(u64, Box<[u8]>)]>,
    reads: crate::source::Reads,
    deferred: Box<[u64]>,
    atomic_resumes: Box<[(u64, u32)]>,
    execution_entry: Option<crate::execution::ExecutionBinding>,
}

/// L1 驻留态产物：机器码留在 Mapping，不重复存 code 字节、exit_slots 或展开态恢复表。
/// 首段 guest 源码与紧凑编码的恢复表合并在单次 `payload` 分配中以消除堆碎片。
pub struct Executable {
    id: u64,
    entry: u64,
    /// 跳转表中的产物入口宿主地址；不可衔接的产物为 0。
    native_entry: u64,
    source_start: u64,
    mapping: Arc<Mapping>,
    offset: usize,
    payload: Box<[u8]>,
    rare: Option<Box<RareMetadata>>,
    code_len: u32,
    source_len: u32,
    target: Target,
    isa: Isa,
}

const _: () = assert!(std::mem::size_of::<Executable>() <= 104);

#[cfg(any(test, feature = "emission"))]
#[path = "tests/emission.rs"]
mod emission;

#[cfg(test)]
mod tests;
