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

uniffi::setup_scaffolding!();

#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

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
