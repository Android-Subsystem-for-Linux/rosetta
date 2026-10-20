//! 双前端、共享 A64 后端的执行端；与旧 a64shim 没有代码或运行时依赖。
#![deny(unsafe_code)]

pub mod backend;
pub mod frontend;
pub mod ir;
pub mod recovery;
pub mod source;
pub mod state;

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[allow(unsafe_code)]
pub mod runtime;
