//! VEX 两阶段状态描述、宽语义校验与寄存器用途辅助。
use super::super::*;

#[derive(Clone, Copy, Default)]
pub(in crate::backend) struct VectorState {
    pub(in crate::backend) wide: bool,
    pub(in crate::backend) upper_pass: bool,
    pub(super) commit: bool,
    pub(super) commit_fp_status: bool,
    pub(super) commit_flags: bool,
    pub(super) commit_gpr: Option<u8>,
    pub(super) narrow_destination: bool,
    instruction_pc: u64,
    next_pc: u64,
    pub(super) clear_destination: Option<u8>,
    clear_mask: u32,
    pub(in crate::backend) memory_offset: u8,
    pub(super) used: u32,
    pub(super) preserve: u32,
    pub(super) destination: Option<u8>,
    pub(super) destination_slot: u8,
}

impl VectorState {
    pub(in crate::backend::vector) fn narrow(
        isa: Isa,
        instruction: &Instruction,
        destination: Option<u8>,
    ) -> Self {
        Self {
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc_for(isa),
            clear_destination: destination,
            memory_offset: 16,
            ..Self::default()
        }
    }

    pub(super) fn zero_upper(isa: Isa, instruction: &Instruction, all: bool) -> Self {
        let clear_mask = match (isa, all) {
            (Isa::X86, true) => 0x00ff_00ff,
            (Isa::X86, false) => 0x00ff_0000,
            (_, true) => u32::MAX,
            (_, false) => 0xffff_0000,
        };
        Self {
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc_for(isa),
            clear_mask,
            memory_offset: 16,
            ..Self::default()
        }
    }

    pub(super) fn wide(
        isa: Isa,
        instruction: &Instruction,
        operation: VectorOp,
        fast_nan: bool,
        fast_round: crate::target::X64FastRound,
    ) -> Result<Self, CompileError> {
        if !wide_supported(operation) {
            return Err(CompileError::Unsupported("256-bit vector operation"));
        }
        let destination = vector_destination(operation);
        let used = operation.used_registers().ok_or(CompileError::Register)?;
        debug_assert!(destination.is_none_or(|d| used & (1 << d) != 0));
        if used.count_ones() > 4 {
            return Err(CompileError::Unsupported(
                "256-bit vector register pressure",
            ));
        }
        let destination_slot = destination.map_or(0, |destination| {
            (used & ((1 << destination) - 1)).count_ones() as u8
        });
        Ok(Self {
            wide: true,
            upper_pass: false,
            commit: false,
            commit_fp_status: wide_commit_fp_status(operation, fast_nan, fast_round),
            commit_flags: matches!(operation, VectorOp::Test { .. }),
            commit_gpr: match operation {
                VectorOp::Mask {
                    destination: Register::Gpr(destination @ 0..=15),
                    ..
                } => Some(destination),
                _ => None,
            },
            narrow_destination: matches!(
                operation,
                VectorOp::PackedConvert {
                    kind: VectorPackedConvert::DoublesToSingles,
                    ..
                } | VectorOp::ToPackedInteger {
                    from: Width::Double,
                    ..
                }
            ),
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc_for(isa),
            clear_destination: None,
            clear_mask: 0,
            memory_offset: wide_memory_offset(operation),
            used,
            preserve: wide_preserve_mask(operation),
            destination,
            destination_slot,
        })
    }

    pub(super) fn wide_memory(
        isa: Isa,
        instruction: &Instruction,
        direction: MemoryDirection,
        register: u8,
    ) -> Self {
        Self {
            wide: true,
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc_for(isa),
            memory_offset: 16,
            used: 1 << register,
            destination: (direction == MemoryDirection::Load).then_some(register),
            destination_slot: 0,
            ..Self::default()
        }
    }

    pub(in crate::backend) fn checkpoint_pc(&self, pc: Pc) -> Pc {
        if self.wide && !self.commit && pc == Pc::Guest(self.next_pc) {
            Pc::Guest(self.instruction_pc)
        } else {
            pc
        }
    }

    pub(in crate::backend) fn clear_vectors(&self, pc: Pc) -> u32 {
        if !self.wide && pc == Pc::Guest(self.next_pc) {
            if self.clear_mask != 0 {
                self.clear_mask
            } else {
                self.clear_destination
                    .map_or(0, |destination| 1 << (16 + destination))
            }
        } else {
            0
        }
    }

    pub(in crate::backend) fn publish_completion(&self) -> bool {
        !self.wide || self.commit
    }
}

fn wide_memory_offset(operation: VectorOp) -> u8 {
    match operation {
        // 16 × 源位宽可超过 u8；按 u16 计算，结果最多 8 字节。
        VectorOp::Widen { from, to, .. } => {
            (16 * u16::from(from.bits()) / u16::from(to.bits())) as u8
        }
        VectorOp::PackedConvert { kind, .. }
            if !matches!(
                kind,
                VectorPackedConvert::DwordsToSingles | VectorPackedConvert::DoublesToSingles
            ) =>
        {
            8
        }
        VectorOp::Broadcast { .. }
        | VectorOp::Shift {
            count: VectorCount::Source(_),
            ..
        } => 0,
        _ => 16,
    }
}

fn wide_preserve_mask(operation: VectorOp) -> u32 {
    match operation {
        VectorOp::Widen {
            source: VectorSource::Register(source),
            ..
        }
        | VectorOp::Broadcast {
            source: VectorSource::Register(source),
            ..
        }
        | VectorOp::PackedConvert {
            kind:
                VectorPackedConvert::SinglesToDoubles
                | VectorPackedConvert::DwordsToDoubles
                | VectorPackedConvert::HalfsToSingles,
            source: VectorSource::Register(source),
            ..
        } => 1 << source,
        _ => 0,
    }
}

fn wide_commit_fp_status(
    operation: VectorOp,
    fast_nan: bool,
    fast_round: crate::target::X64FastRound,
) -> bool {
    match operation {
        VectorOp::PackedConvert { kind, .. } => match kind {
            VectorPackedConvert::DwordsToSingles | VectorPackedConvert::DwordsToDoubles => {
                !fast_round.integer_to_float()
            }
            VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::HalfsToSingles => {
                !fast_nan
            }
            VectorPackedConvert::DoublesToSingles => !(fast_nan && fast_round.float_to_integer()),
        },
        VectorOp::ToPackedInteger { .. } | VectorOp::Round { .. } => !fast_round.float_to_integer(),
        VectorOp::FpBinary { .. } | VectorOp::Predicate { .. } => !fast_nan,
        VectorOp::DotProduct { control, .. } => control & 0xf0 != 0,
        VectorOp::FpUnary { kind, .. } => {
            !matches!(
                kind,
                VectorFpUnary::Reciprocal
                    | VectorFpUnary::ReciprocalScalar
                    | VectorFpUnary::ReciprocalSquareRoot
                    | VectorFpUnary::ReciprocalSquareRootScalar
            ) && !fast_nan
        }
        _ => false,
    }
}

pub(super) fn vector_indices(mut used: u32) -> impl Iterator<Item = u8> {
    core::iter::from_fn(move || {
        (used != 0).then(|| {
            let index = used.trailing_zeros() as u8;
            used &= used - 1;
            index
        })
    })
}

pub(super) fn vector_destination(operation: VectorOp) -> Option<u8> {
    match operation {
        VectorOp::Shift { destination, .. }
        | VectorOp::PackedConvert { destination, .. }
        | VectorOp::Duplicate { destination, .. }
        | VectorOp::Move { destination, .. }
        | VectorOp::Broadcast { destination, .. }
        | VectorOp::PermuteWithin { destination, .. }
        | VectorOp::Permute32 { destination, .. }
        | VectorOp::Permute64 { destination, .. }
        | VectorOp::Permute128 { destination, .. }
        | VectorOp::Insert128 { destination, .. }
        | VectorOp::ScalarInsert { destination, .. }
        | VectorOp::Convert { destination, .. }
        | VectorOp::ToPackedInteger { destination, .. }
        | VectorOp::FromGeneral { destination, .. }
        | VectorOp::FromInteger { destination, .. }
        | VectorOp::InsertGeneral { destination, .. }
        | VectorOp::Predicate { destination, .. }
        | VectorOp::MinMax { destination, .. }
        | VectorOp::Shuffle { destination, .. }
        | VectorOp::Binary { destination, .. }
        | VectorOp::CryptoBinary { destination, .. }
        | VectorOp::CryptoUnary { destination, .. }
        | VectorOp::Hash { destination, .. }
        | VectorOp::Unary { destination, .. }
        | VectorOp::FpUnary { destination, .. }
        | VectorOp::Round { destination, .. }
        | VectorOp::InsertLane { destination, .. }
        | VectorOp::FpBinary { destination, .. }
        | VectorOp::DotProduct { destination, .. }
        | VectorOp::InsertFloat { destination, .. }
        | VectorOp::Fma { destination, .. }
        | VectorOp::Select { destination, .. }
        | VectorOp::Widen { destination, .. }
        | VectorOp::Extract128 {
            destination: VectorDestination::Register(destination),
            ..
        } => Some(destination),
        VectorOp::PartialMemory {
            direction: MemoryDirection::Load,
            register,
            ..
        }
        | VectorOp::MaskMemory {
            direction: MemoryDirection::Load,
            register,
            ..
        } => Some(register),
        VectorOp::Extract128 {
            destination: VectorDestination::Memory(_),
            ..
        }
        | VectorOp::MaskMemory {
            direction: MemoryDirection::Store,
            ..
        }
        | VectorOp::ToInteger { .. }
        | VectorOp::ToGeneral { .. }
        | VectorOp::ExtractGeneral { .. }
        | VectorOp::Mask { .. }
        | VectorOp::Compare { .. }
        | VectorOp::Test { .. }
        | VectorOp::PartialMemory {
            direction: MemoryDirection::Store,
            ..
        } => None,
    }
}

fn wide_supported(operation: VectorOp) -> bool {
    match operation {
        VectorOp::MaskMemory { width, .. } => width != Width::Byte,
        VectorOp::Shift { .. }
        | VectorOp::PackedConvert { .. }
        | VectorOp::Duplicate { .. }
        | VectorOp::Move { .. }
        | VectorOp::Broadcast { .. }
        | VectorOp::PermuteWithin { .. }
        | VectorOp::Permute32 { .. }
        | VectorOp::Permute64 { .. }
        | VectorOp::Permute128 { .. }
        | VectorOp::Insert128 { .. }
        | VectorOp::ToPackedInteger { .. }
        | VectorOp::Shuffle { .. }
        | VectorOp::Binary { .. }
        | VectorOp::Unary { .. }
        | VectorOp::Select { .. }
        | VectorOp::Widen { .. }
        | VectorOp::Mask { .. }
        | VectorOp::Test { .. } => true,
        VectorOp::DotProduct {
            width: Width::Word, ..
        } => true,
        VectorOp::Predicate { scalar, .. }
        | VectorOp::Round { scalar, .. }
        | VectorOp::FpBinary { scalar, .. }
        | VectorOp::Fma { scalar, .. } => !scalar,
        VectorOp::FpUnary { kind, .. } => !matches!(
            kind,
            VectorFpUnary::ScalarSquareRoot(_)
                | VectorFpUnary::ReciprocalScalar
                | VectorFpUnary::ReciprocalSquareRootScalar
        ),
        _ => false,
    }
}
