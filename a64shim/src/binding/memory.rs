//! ARM64 客体逻辑地址到执行进程地址的指令级转换。
//!
//! 实现已拆分至 xlate/(decode 解码、emit 发射、run 摊销、whitelist 白名单);
//! 本模块仅保留原有 `binding::memory::` 路径的兼容重导出。

pub use super::xlate::{RunState, rewrite, verbatim_run_safe};
