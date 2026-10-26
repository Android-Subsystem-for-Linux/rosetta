//! 已完成内存读取后的向量提交；只使用捕获现场，不重读guest内存。
use super::{Frame, NativeState, RecoveryError};
use crate::ir::VectorBinary;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCompletion {
    Move {
        destination: u8,
        source: u8,
    },
    Binary {
        kind: VectorBinary,
        destination: u8,
        left: u8,
        right: u8,
    },
}

impl VectorCompletion {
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
        let (destination, value) = match self {
            Self::Move {
                destination,
                source,
            } => (destination, read(source)?),
            Self::Binary {
                kind,
                destination,
                left,
                right,
            } => (destination, kind.evaluate(read(left)?, read(right)?)),
        };
        *result
            .q
            .get_mut(usize::from(destination))
            .ok_or(RecoveryError::Register)? = value;
        Ok(())
    }
}
