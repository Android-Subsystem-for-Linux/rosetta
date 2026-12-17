//! SSE整体计数移位；计数不套用标量SHL的低位掩码。
use super::{VectorSource, Width};
use crate::ir::ShiftKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCount {
    Immediate(u8),
    Source(VectorSource),
    Lanes(VectorSource),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorShift {
    Lanes { kind: ShiftKind, width: Width },
    Bytes { left: bool },
}
