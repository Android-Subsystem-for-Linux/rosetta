//! 执行端的生命周期和调度。所有原生效果集中在三个叶模块。
#![deny(unsafe_code)]

#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod asm;
#[cfg(target_os = "android")]
pub mod bootstrap;
#[cfg(target_os = "android")]
pub mod cache;
#[cfg(target_os = "android")]
pub mod control;
#[cfg(target_os = "android")]
pub mod engine;
#[cfg(target_os = "android")]
pub mod files;
#[cfg(target_os = "android")]
pub mod memory;
#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod signal;
#[allow(unsafe_code)]
#[cfg(target_os = "android")]
pub mod sys;
