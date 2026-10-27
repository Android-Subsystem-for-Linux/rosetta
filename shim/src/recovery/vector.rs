//! 向量与掩码的冷提交；只使用捕获现场，不重读guest内存。
use super::{Frame, Layout, Location, NativeState, RecoveryError};
use crate::ir::{Register, VectorBinary, VectorShift, VectorShuffle, Width};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorCompletion {
    Shift {
        kind: VectorShift,
        destination: u8,
        count: Location,
    },
    Mask {
        destination: Register,
        source: u8,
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
    Insert {
        destination: u8,
        source: u8,
        high: bool,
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
        if let Self::Mask {
            destination,
            source,
            width,
        } = self
        {
            return Self::recover_mask(native, result, destination, source, width);
        }
        let read = |index: u8| {
            native
                .q
                .get(usize::from(index))
                .copied()
                .ok_or(RecoveryError::Register)
        };
        if let Self::Insert {
            destination,
            source,
            high,
        } = self
        {
            let mut value = read(destination)?;
            let source = read(source)?;
            let start = if high { 8 } else { 0 };
            value[start..start + 8].copy_from_slice(&source[..8]);
            *result
                .q
                .get_mut(usize::from(destination))
                .ok_or(RecoveryError::Register)? = value;
            return Ok(());
        }
        let (destination, value) = match self {
            Self::Shift {
                kind,
                destination,
                count,
            } => (
                destination,
                kind.evaluate(read(destination)?, count.read(native, result)?),
            ),
            Self::Mask { .. } => unreachable!("scalar result handled above"),
            Self::Shuffle {
                kind,
                destination,
                left,
                source,
                control,
            } => (
                destination,
                kind.evaluate(read(left)?, read(source)?, control),
            ),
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
            Self::Insert { .. } => unreachable!("partial vector handled above"),
        };
        *result
            .q
            .get_mut(usize::from(destination))
            .ok_or(RecoveryError::Register)? = value;
        Ok(())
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
