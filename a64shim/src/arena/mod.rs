//! 进程级代码缓存。原生内存效果集中在 mem,表和生命周期使用类型化值。
#![deny(unsafe_code)]

pub mod cache;
pub mod lifecycle;
#[allow(unsafe_code)]
pub mod mem;
pub mod table;
