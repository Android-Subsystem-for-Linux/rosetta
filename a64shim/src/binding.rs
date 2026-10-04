//! 宿主语言边界的类型化入口。所有对象留在所属进程,跨进程传递由
//! Binder 或原版共享协议负责;原生效果集中到 runtime 的叶模块。
#![forbid(unsafe_code)]

#[cfg(target_os = "android")]
pub use crate::Executor;
pub use crate::ShimError;

#[cfg(target_os = "android")]
pub use crate::runtime::bootstrap::{Bootstrap, Ready};
