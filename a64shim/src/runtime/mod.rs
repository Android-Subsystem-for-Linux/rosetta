//! 执行端的生命周期和调度。所有原生效果集中在三个叶模块。
#![deny(unsafe_code)]
pub(crate) mod source;

#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod asm;
#[cfg(target_os = "android")]
pub mod bootstrap;
#[cfg(target_os = "android")]
pub mod engine;
#[cfg(target_os = "android")]
pub mod memory;
#[cfg(target_os = "android")]
mod metrics;
#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod signal;
#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod sys;
