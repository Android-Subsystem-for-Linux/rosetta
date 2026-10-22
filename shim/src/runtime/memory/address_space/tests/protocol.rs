//! 真正VMA、整页字节与映射来源验证；不解释或镜像Ledger内部标记。
mod boundaries;
mod fixture;
mod mutation;
mod permissions;
mod retirement;
mod validation;

use super::*;
