//! 原生参考只使用真实 A64 asm，不调用 Compiler 或恢复器求答案。
mod failure;
mod ordered;
mod update;
mod zero;

pub(super) struct Native;
