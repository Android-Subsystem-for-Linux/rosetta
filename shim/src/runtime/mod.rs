//! 原生执行、映射与指令缓存维护；本模块是新引擎唯一的 unsafe 边界。

#[cfg(test)]
use crate::{backend::Artifact, ir::ExitKind, state::Frame};
#[cfg(test)]
use std::io;
use std::sync::Arc;

use arena::Mapping;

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
pub use cache::{ArtifactCacheError, ArtifactCachePage, ArtifactCacheStore, CachedArtifact};
pub use execution::{ExecutionThread, Stop};
pub use native::JumpTables;
pub use run_control::{ExecutionPermit, RunControl, Suspension};
pub use signal::pipe::KillReceiver;
pub use signal::wake::Wake;
pub use signal::{Fault, SignalInfo};

/// 不可变产物与其在执行映射中的位置；持有唯一源码字节。
pub struct Executable {
    artifact: Arc<crate::backend::Artifact>,
    mapping: Arc<Mapping>,
    offset: usize,
    /// 跳转表中的产物入口宿主地址；不可衔接的产物为 0。
    entry: u64,
}

#[cfg(any(test, feature = "emission"))]
#[path = "tests/emission.rs"]
mod emission;

#[cfg(test)]
mod tests;
