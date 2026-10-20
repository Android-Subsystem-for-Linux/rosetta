//! 源码是带 ISA 和地址的原始字节；不把 x64 强制转换成 A64 指令字。
#![forbid(unsafe_code)]

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Isa {
    A64,
    X64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    isa: Isa,
    start: u64,
    bytes: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    #[error("源码为空")]
    Empty,
    #[error("源码地址范围溢出")]
    Overflow,
    #[error("A64 源码地址或长度没有四字节对齐")]
    Alignment,
}

impl Source {
    pub fn new(isa: Isa, start: u64, bytes: impl Into<Arc<[u8]>>) -> Result<Self, SourceError> {
        let bytes = bytes.into();
        if bytes.is_empty() {
            return Err(SourceError::Empty);
        }
        start
            .checked_add(bytes.len() as u64)
            .ok_or(SourceError::Overflow)?;
        if isa == Isa::A64 && (!start.is_multiple_of(4) || !bytes.len().is_multiple_of(4)) {
            return Err(SourceError::Alignment);
        }
        Ok(Self { isa, start, bytes })
    }

    pub fn isa(&self) -> Isa {
        self.isa
    }
    pub fn start(&self) -> u64 {
        self.start
    }
    pub fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// 精确字节相等；hash 只能用于索引，不能作为一致性证明。
    pub fn matches(&self, observed: &[u8]) -> bool {
        self.bytes.as_ref() == observed
    }
}
