//! 向量与掩码的冷提交；只使用捕获现场，不重读guest内存。
use super::{Frame, Layout, Location, NativeState, RecoveryError};
use crate::ir::{
    Register, VectorBinary, VectorCompare, VectorFpUnary, VectorShift, VectorShuffle, VectorUnary,
    Width,
};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCompletion {
    Shift {
        kind: VectorShift,
        destination: u8,
        left: u8,
        count: Location,
    },
    ShiftLanes {
        kind: VectorShift,
        destination: u8,
        left: u8,
        count: u8,
    },
    Mask {
        destination: Register,
        source: u8,
        width: Width,
    },
    Compare {
        kind: VectorCompare,
        left: u8,
        right: u8,
        width: Width,
    },
    Convert {
        destination: u8,
        left: u8,
        source: u8,
        from: Width,
        to: Width,
    },
    ScalarResult {
        destination: u8,
        left: u8,
        source: u8,
        width: Width,
        invalid: Location,
    },
    ToInteger {
        destination: Register,
        value: Location,
        status: Location,
        width: Width,
    },
    Shuffle {
        kind: VectorShuffle,
        destination: u8,
        left: u8,
        source: u8,
        control: u8,
    },
    Move {
        destination: u8,
        source: u8,
    },
    Broadcast {
        destination: u8,
        source: u8,
        width: crate::ir::SimdWidth,
    },
    Reciprocal {
        destination: u8,
        source: u8,
    },
    InsertGeneral {
        destination: u8,
        left: u8,
        value: Location,
        width: Width,
        lane: u8,
    },
    Insert {
        destination: u8,
        left: u8,
        source: u8,
        high: bool,
    },
    Binary {
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: u8,
    },
    Unary {
        kind: VectorUnary,
        destination: u8,
        source: u8,
    },
    Select {
        destination: u8,
        left: u8,
        right: u8,
        mask: u8,
        width: Width,
    },
    Widen {
        destination: u8,
        source: u8,
        from: Width,
        to: Width,
        signed: bool,
    },
    FpResult {
        destination: u8,
        source: u8,
        status: Location,
    },
    Test {
        left: u8,
        right: u8,
    },
}

impl VectorCompletion {
    fn write_q(result: &mut Frame, destination: u8, value: [u8; 16]) -> Result<(), RecoveryError> {
        *result
            .q
            .get_mut(usize::from(destination))
            .ok_or(RecoveryError::Register)? = value;
        Ok(())
    }

    pub(super) fn recover(
        self,
        native: &NativeState,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        let read = |index: u8| {
            native
                .q
                .get(usize::from(index))
                .copied()
                .ok_or(RecoveryError::Register)
        };
        match self {
            Self::Mask {
                destination,
                source,
                width,
            } => Self::recover_mask(native, result, destination, source, width),
            Self::Compare {
                kind,
                left,
                right,
                width,
            } => Self::recover_compare(result, kind, read(left)?, read(right)?, width),
            Self::ToInteger {
                destination,
                value,
                status,
                width,
            } => {
                let converted = value.read(native, result)?;
                let status = status.read(native, result)?;
                Layout::write(destination, converted, width, result)?;
                result.mxcsr |= status;
                Ok(())
            }
            Self::Test { left, right } => {
                let (left, right) = (read(left)?, read(right)?);
                let zero = |invert| {
                    (0..16).all(|index| {
                        let left = if invert { !left[index] } else { left[index] };
                        left & right[index] == 0
                    })
                };
                result.flags =
                    (result.flags & !0x8d5) | u64::from(zero(true)) | (u64::from(zero(false)) << 6);
                result.deferred = [0; 4];
                Ok(())
            }
            Self::Reciprocal {
                destination,
                source,
            } => Self::write_q(
                result,
                destination,
                VectorFpUnary::reciprocal(read(source)?),
            ),
            Self::Broadcast {
                destination,
                source,
                width,
            } => {
                let bytes = usize::from(width.bytes());
                if !matches!(bytes, 1 | 2 | 4 | 8 | 16) {
                    return Err(RecoveryError::Operation);
                }
                let source = read(source)?;
                let value = core::array::from_fn(|index| source[index % bytes]);
                Self::write_q(result, destination, value)
            }
            Self::InsertGeneral {
                destination,
                left,
                value,
                width,
                lane,
            } => {
                let bytes = usize::from(width.bits() / 8);
                if usize::from(lane) >= 16 / bytes {
                    return Err(RecoveryError::Operation);
                }
                let start = usize::from(lane) * bytes;
                let mut output = read(left)?;
                output[start..start + bytes]
                    .copy_from_slice(&value.read(native, result)?.to_le_bytes()[..bytes]);
                Self::write_q(result, destination, output)
            }
            Self::Convert {
                destination,
                left,
                source,
                from,
                to,
            } => {
                let value = Self::recover_convert(result, read(left)?, read(source)?, from, to)?;
                Self::write_q(result, destination, value)
            }
            Self::ScalarResult {
                destination,
                left,
                source,
                width,
                invalid,
            } => {
                let bytes = usize::from(width.bits() / 8);
                if !matches!(width, Width::Word | Width::Double) {
                    return Err(RecoveryError::Operation);
                }
                let mut value = read(left)?;
                value[..bytes].copy_from_slice(&read(source)?[..bytes]);
                if invalid.read(native, result)? & 1 != 0 {
                    result.mxcsr |= 1;
                }
                Self::write_q(result, destination, value)
            }
            Self::Select {
                destination,
                left,
                right,
                mask,
                width,
            } => {
                let bytes = usize::from(width.bits() / 8);
                if !matches!(width, Width::Byte | Width::Word | Width::Double) {
                    return Err(RecoveryError::Operation);
                }
                let mut value = read(left)?;
                let source = read(right)?;
                let mask = read(mask)?;
                for start in (0..16).step_by(bytes) {
                    if mask[start + bytes - 1] & 0x80 != 0 {
                        value[start..start + bytes].copy_from_slice(&source[start..start + bytes]);
                    }
                }
                Self::write_q(result, destination, value)
            }
            Self::Widen {
                destination,
                source,
                from,
                to,
                signed,
            } => {
                let value = Self::recover_widen(read(source)?, from, to, signed)?;
                Self::write_q(result, destination, value)
            }
            Self::FpResult {
                destination,
                source,
                status,
            } => {
                let status = status.read(native, result)?;
                Self::write_q(result, destination, read(source)?)?;
                result.mxcsr |= status & 0x3f;
                Ok(())
            }
            Self::Insert {
                destination,
                left,
                source,
                high,
            } => {
                let mut value = read(left)?;
                let source = read(source)?;
                let start = if high { 8 } else { 0 };
                value[start..start + 8].copy_from_slice(&source[..8]);
                Self::write_q(result, destination, value)
            }
            Self::Shift {
                kind,
                destination,
                left,
                count,
            } => Self::write_q(
                result,
                destination,
                kind.evaluate(read(left)?, count.read(native, result)?),
            ),
            Self::ShiftLanes {
                kind,
                destination,
                left,
                count,
            } => Self::write_q(
                result,
                destination,
                kind.evaluate_lanes(read(left)?, read(count)?),
            ),
            Self::Shuffle {
                kind,
                destination,
                left,
                source,
                control,
            } => Self::write_q(
                result,
                destination,
                kind.evaluate(read(left)?, read(source)?, control),
            ),
            Self::Move {
                destination,
                source,
            } => Self::write_q(result, destination, read(source)?),
            Self::Binary {
                kind,
                destination,
                left,
                right,
            } => Self::write_q(
                result,
                destination,
                kind.evaluate(read(left)?, read(right)?),
            ),
            Self::Unary {
                kind,
                destination,
                source,
            } => Self::write_q(result, destination, kind.evaluate(read(source)?)),
        }
    }

    fn recover_compare(
        result: &mut Frame,
        kind: VectorCompare,
        left: [u8; 16],
        right: [u8; 16],
        width: Width,
    ) -> Result<(), RecoveryError> {
        let (left, left_nan, left_signaling) = Self::compare_scalar(left, width)?;
        let (right, right_nan, right_signaling) = Self::compare_scalar(right, width)?;
        let flags = match left.partial_cmp(&right) {
            Some(core::cmp::Ordering::Less) => 0x01,
            Some(core::cmp::Ordering::Equal) => 0x40,
            Some(core::cmp::Ordering::Greater) => 0,
            None => 0x45,
        };
        result.flags = (result.flags & !0x8d5) | flags;
        result.deferred = [0; 4];
        let invalid = match kind {
            VectorCompare::Unordered => left_signaling || right_signaling,
            VectorCompare::Ordered => left_nan || right_nan,
        };
        if invalid {
            result.mxcsr |= 1;
        }
        Ok(())
    }

    fn compare_scalar(bytes: [u8; 16], width: Width) -> Result<(f64, bool, bool), RecoveryError> {
        Ok(match width {
            Width::Word => {
                let bits =
                    u32::from_le_bytes(bytes[..4].try_into().map_err(|_| RecoveryError::Register)?);
                let exponent = (bits >> 23) & 0xff;
                let fraction = bits & 0x7f_ffff;
                let nan = exponent == 0xff && fraction != 0;
                (
                    f32::from_bits(bits) as f64,
                    nan,
                    nan && bits & 0x40_0000 == 0,
                )
            }
            Width::Double => {
                let bits =
                    u64::from_le_bytes(bytes[..8].try_into().map_err(|_| RecoveryError::Register)?);
                let exponent = (bits >> 52) & 0x7ff;
                let fraction = bits & 0xf_ffff_ffff_ffff;
                let nan = exponent == 0x7ff && fraction != 0;
                (
                    f64::from_bits(bits),
                    nan,
                    nan && bits & 0x8_0000_0000_0000 == 0,
                )
            }
            _ => return Err(RecoveryError::Operation),
        })
    }

    fn recover_convert(
        result: &mut Frame,
        mut destination: [u8; 16],
        source: [u8; 16],
        from: Width,
        to: Width,
    ) -> Result<[u8; 16], RecoveryError> {
        if from != Width::Word || to != Width::Double {
            return Err(RecoveryError::Operation);
        }
        let bits = u32::from_le_bytes(
            source[..4]
                .try_into()
                .map_err(|_| RecoveryError::Register)?,
        );
        let fraction = bits & 0x007f_ffff;
        let nan = bits & 0x7f80_0000 == 0x7f80_0000 && fraction != 0;
        let converted = if nan {
            // x86 精度转换保留符号和 payload，并将 SNaN quiet 化；位域由 23 位移到 52 位。
            (u64::from(bits & 0x8000_0000) << 32)
                | 0x7ff0_0000_0000_0000
                | (u64::from(fraction) << 29)
                | 0x0008_0000_0000_0000
        } else {
            f64::from(f32::from_bits(bits)).to_bits()
        };
        destination[..8].copy_from_slice(&converted.to_le_bytes());
        if nan && bits & 0x0040_0000 == 0 {
            result.mxcsr |= 1;
        }
        Ok(destination)
    }

    fn recover_widen(
        source: [u8; 16],
        from: Width,
        to: Width,
        signed: bool,
    ) -> Result<[u8; 16], RecoveryError> {
        if from.bits() >= to.bits() {
            return Err(RecoveryError::Operation);
        }
        let (from_bytes, to_bytes) = (usize::from(from.bits() / 8), usize::from(to.bits() / 8));
        let mut result = [0; 16];
        for lane in 0..16 / to_bytes {
            let start = lane * from_bytes;
            let raw = (0..from_bytes).fold(0_u64, |value, byte| {
                value | (u64::from(source[start + byte]) << (byte * 8))
            });
            let value = if signed {
                let shift = 64 - from.bits();
                (((raw << shift) as i64) >> shift) as u64
            } else {
                raw
            };
            result[lane * to_bytes..(lane + 1) * to_bytes]
                .copy_from_slice(&value.to_le_bytes()[..to_bytes]);
        }
        Ok(result)
    }

    fn recover_mask(
        native: &NativeState,
        result: &mut Frame,
        destination: Register,
        source: u8,
        width: Width,
    ) -> Result<(), RecoveryError> {
        let source = native
            .q
            .get(usize::from(source))
            .ok_or(RecoveryError::Register)?;
        let bytes = usize::from(width.bits() / 8);
        let value = (0..16 / bytes).fold(0u64, |mask, lane| {
            mask | (u64::from(source[(lane + 1) * bytes - 1] >> 7) << lane)
        });
        Layout::write(destination, value, Width::Word, result)
    }
}
