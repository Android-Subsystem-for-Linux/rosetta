//! 原生执行、映射与指令缓存维护；本模块是新引擎唯一的 unsafe 边界。

#[cfg(test)]
use crate::{backend::Artifact, ir::ExitKind, state::Frame};
#[cfg(test)]
use std::io;
use std::sync::Arc;

use arena::Mapping;
use native::{NativeEntry, NativeSegment};

mod arena;
mod asm;
mod atomic_sync;
mod cache;
pub mod context;
pub mod control;
mod execution;
pub mod files;
pub mod filter;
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
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/abi/hosted_arm64.rs"));
}
pub use arena::Arena;
pub(super) use cache::Cache;
pub use execution::{ExecutionThread, Stop};
pub use native::NativeCache;
pub use run_control::{ExecutionPermit, RunControl, Suspension};
pub use signal::pipe::KillReceiver;
pub use signal::wake::Wake;
pub use signal::{Fault, SignalInfo};

/// 不可变产物、执行映射和原生只读 header；持有唯一源码字节及其视图。
#[repr(C)]
pub struct Executable {
    artifact: Arc<crate::backend::Artifact>,
    mapping: Arc<Mapping>,
    offset: usize,
    native: NativeEntry,
    _native_segments: Box<[NativeSegment]>,
}

#[cfg(any(test, feature = "emission"))]
#[path = "tests/emission.rs"]
mod emission;

#[cfg(test)]
mod tests;
