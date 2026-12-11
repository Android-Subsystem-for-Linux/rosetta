//! Rust 独立实现的双前端 DBT；研究参照不成为执行端的运行时依赖。
#![deny(unsafe_code)]

pub mod backend;
pub mod bootstrap;
pub mod execution;
pub mod frontend;
pub mod ir;
pub mod recovery;
pub mod source;
pub mod state;
pub mod target;

// 只读生成的共享布局含尚未接入的 sysmsg/queue 常量，不手写第二份字段。
#[allow(dead_code)]
#[allow(clippy::all, clippy::pedantic, clippy::nursery)]
pub(crate) mod abi {
    include!(concat!(env!("OUT_DIR"), "/hosted_arm64.rs"));

    /// systrap 的 syscallThreadMessageSize：Sentry 与 stub 消息各占一页。上游为运行时
    /// 页大小改成了变量，生成器无法导出，这里按同一定义派生。
    pub const SYSTRAP_SYSCALL_THREAD_MESSAGE_SIZE: i64 = 2 * SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET;
}

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[global_allocator]
static GLOBAL_ALLOCATOR: rosetta_mimalloc::MiMalloc = rosetta_mimalloc::MiMalloc;

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[allow(unsafe_code)]
pub mod runtime;

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
pub use runtime::hosted::Executor;
