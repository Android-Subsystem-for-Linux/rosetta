//! 向量双状态冷提交（向量/GPR/标志 + MXCSR）；只提交已计算的寄存器结果，不做软件 SIMD 运算。
use super::{Frame, Layout, Location, NativeState, RecoveryError};
use crate::ir::{Register, Width};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCompletion {
    FpResult {
        destination: u8,
        source: u8,
        status: Location,
    },
    ToInteger {
        destination: Register,
        value: Location,
        status: Location,
        width: Width,
    },
    FlagsAndStatus {
        flags: Location,
        status: Location,
    },
}

impl VectorCompletion {
    pub(super) fn recover(
        self,
        native: &NativeState,
        result: &mut Frame,
    ) -> Result<(), RecoveryError> {
        let status = match self {
            Self::FpResult {
                destination,
                source,
                status,
            } => {
                let value = *native
                    .q
                    .get(usize::from(source))
                    .ok_or(RecoveryError::Register)?;
                let status = status.read(native, result)?;
                *result
                    .q
                    .get_mut(usize::from(destination))
                    .ok_or(RecoveryError::Register)? = value;
                status
            }
            Self::ToInteger {
                destination,
                value,
                status,
                width,
            } => {
                let converted = value.read(native, result)?;
                let status = status.read(native, result)?;
                Layout::write(destination, converted, width, result)?;
                status
            }
            Self::FlagsAndStatus { flags, status } => {
                let flags = flags.read(native, result)?;
                let status = status.read(native, result)?;
                result.flags = flags;
                result.deferred = [0; 4];
                status
            }
        };
        result.mxcsr |= status & 0x3f;
        Ok(())
    }
}
