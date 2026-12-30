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
mod execution;
pub mod files;
pub mod filter;
mod futex;
mod gate;
pub mod hosted;
pub mod memory;
mod mmap;
pub(crate) mod native;
pub mod protocol;
mod run_control;
mod scratch;
mod shared;
mod signal;
mod soft_mmu;

pub(crate) use crate::abi;
pub use arena::Arena;
pub(super) use cache::Cache;
pub(in crate::runtime) use cache::CachePool;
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
    asl_mimalloc::collect(true);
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
    x64_features: u8,
    /// 位 0 = `has_soft_mmu`，位 1 = `has_a64_exclusive`，位 2 = `needs_atomic_sync`。
    soft_mmu_flags: u8,
}

const _: () = assert!(std::mem::size_of::<Executable>() <= 104);

#[cfg(any(test, feature = "emission"))]
#[path = "tests/emission.rs"]
mod emission;

#[cfg(test)]
mod tests;
