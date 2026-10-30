//! SSE整体计数移位；计数不套用标量SHL的低位掩码。
use super::{VectorSource, Width};
use crate::ir::ShiftKind;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCount {
    Immediate(u8),
    Source(VectorSource),
    Lanes(VectorSource),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorShift {
    Lanes { kind: ShiftKind, width: Width },
    Bytes { left: bool },
}

impl VectorShift {
    pub fn evaluate(self, source: [u8; 16], count: u64) -> [u8; 16] {
        let (kind, width) = match self {
            Self::Lanes { kind, width } => (kind, width),
            Self::Bytes { left } => return Self::bytes(source, count, left),
        };
        let bits = u64::from(width.bits());
        if kind != ShiftKind::Arithmetic && count >= bits {
            return [0; 16];
        }
        let count = count.min(bits - 1) as u32;
        let bytes = usize::from(width.bits() / 8);
        let mut result = [0; 16];
        for start in (0..16).step_by(bytes) {
            let mut lane = [0; 8];
            lane[..bytes].copy_from_slice(&source[start..start + bytes]);
            let value = u64::from_le_bytes(lane);
            let value = match kind {
                ShiftKind::Left => value << count,
                ShiftKind::Right => value >> count,
                ShiftKind::Arithmetic => {
                    let extend = 64 - width.bits();
                    ((((value << extend) as i64) >> extend) >> count) as u64
                }
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }

    pub fn evaluate_lanes(self, source: [u8; 16], count: [u8; 16]) -> [u8; 16] {
        let Self::Lanes { kind, width } = self else {
            unreachable!("per-lane shift requires a lane operation")
        };
        let bits = u64::from(width.bits());
        let bytes = usize::from(width.bits() / 8);
        let mut result = [0; 16];
        for start in (0..16).step_by(bytes) {
            let mut lane = [0; 8];
            lane[..bytes].copy_from_slice(&source[start..start + bytes]);
            let value = u64::from_le_bytes(lane);
            let mut count_lane = [0; 8];
            count_lane[..bytes].copy_from_slice(&count[start..start + bytes]);
            let count = u64::from_le_bytes(count_lane);
            if kind != ShiftKind::Arithmetic && count >= bits {
                continue;
            }
            let count = count.min(bits - 1) as u32;
            let value = match kind {
                ShiftKind::Left => value << count,
                ShiftKind::Right => value >> count,
                ShiftKind::Arithmetic => {
                    let extend = 64 - width.bits();
                    ((((value << extend) as i64) >> extend) >> count) as u64
                }
            };
            result[start..start + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        result
    }

    fn bytes(source: [u8; 16], count: u64, left: bool) -> [u8; 16] {
        let mut result = [0; 16];
        if count < 16 {
            let count = count as usize;
            if left {
                result[count..].copy_from_slice(&source[..16 - count]);
            } else {
                result[..16 - count].copy_from_slice(&source[count..]);
            }
        }
        result
    }
}
