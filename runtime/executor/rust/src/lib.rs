//! Rust 独立实现的双前端 DBT；研究参照不成为执行端的运行时依赖。
#![deny(unsafe_code)]

pub mod backend;
pub mod bootstrap;
pub mod execution;
pub mod frontend;
pub(crate) mod helpers;
pub mod ir;
pub mod recovery;
pub(crate) mod soft_mmu;
pub mod source;
pub mod state;
pub mod target;

// 只读生成的共享布局由 //tools/hosted-abi 从 contracts/abi/go/hosted 导出，不手写第二份字段。
#[allow(dead_code)]
#[allow(clippy::all, clippy::pedantic, clippy::nursery)]
pub(crate) mod abi {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/hosted_arm64.rs"));
}

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[global_allocator]
static GLOBAL_ALLOCATOR: asl_mimalloc::MiMalloc = asl_mimalloc::MiMalloc;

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
