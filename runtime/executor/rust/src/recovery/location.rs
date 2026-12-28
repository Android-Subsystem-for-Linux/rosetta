//! 从原生寄存器与 canonical home 读取恢复值；不访问 guest 内存。
use super::*;

impl Location {
    pub(super) fn read(self, native: &NativeState, frame: &Frame) -> Result<u64, RecoveryError> {
        match self {
            Self::Hardware(index) => native
                .gpr
                .get(usize::from(index))
                .copied()
                .ok_or(RecoveryError::Register),
            Self::GuestAddress(index) => Ok(Self::Hardware(index)
                .read(native, frame)?
                .wrapping_sub(frame.window_base)),
            Self::Displaced { hardware, delta } => {
                let value = Self::Hardware(hardware)
                    .read(native, frame)?
                    .wrapping_add_signed(delta);
                Ok(if frame.isa() == Isa::X86 {
                    u64::from(value as u32)
                } else {
                    value
                })
            }
            Self::DisplacedSp(delta) => {
                if frame.isa() != Isa::A64 {
                    return Err(RecoveryError::Operation);
                }
                Ok(native
                    .sp
                    .wrapping_sub(frame.window_base)
                    .wrapping_add_signed(delta))
            }
            Self::VectorLane { vector, lane } => native
                .q
                .get(usize::from(vector))
                .and_then(|vector| vector.as_chunks::<8>().0.get(usize::from(lane)))
                .copied()
                .map(u64::from_le_bytes)
                .ok_or(RecoveryError::Register),
            Self::Partial {
                hardware,
                original,
                shift,
                width,
            } => {
                let max_gpr = if frame.isa() == Isa::X86 { 8 } else { 16 };
                if !frame.isa().is_x86_family()
                    || original >= max_gpr
                    || width == Width::Double
                    || (shift != 0 && (shift != 8 || width != Width::Byte))
                {
                    return Err(RecoveryError::Operation);
                }
                let low = Self::Hardware(hardware).read(native, frame)?;
                let mask = width.mask();
                if width == Width::Word {
                    return Ok(low & mask);
                }
                let high = native.gpr[usize::from(original)];
                Ok((high & !(mask << shift)) | ((low & mask) << shift))
            }
            Self::X64Conditional {
                predicate,
                value,
                original,
                width,
            } => {
                let max_gpr = if frame.isa() == Isa::X86 { 8 } else { 16 };
                if !frame.isa().is_x86_family() || original >= max_gpr || width == Width::Byte {
                    return Err(RecoveryError::Operation);
                }
                let hardware = if Self::Hardware(predicate).read(native, frame)? != 0 {
                    value
                } else {
                    original
                };
                if width == Width::Double {
                    Self::Hardware(hardware).read(native, frame)
                } else {
                    Self::Partial {
                        hardware,
                        original,
                        shift: 0,
                        width,
                    }
                    .read(native, frame)
                }
            }
            Self::Frame(register) => Layout::read(Value::Register(register), frame),
            Self::GuestPc(value) | Self::Constant(value) => Ok(value),
        }
    }
}

impl From<Value> for Location {
    fn from(value: Value) -> Self {
        match value {
            Value::Register(register) => Self::Frame(register),
            Value::Immediate(value) => Self::Constant(value),
            Value::GuestPc(value) => Self::GuestPc(value),
        }
    }
}
