//! VEX 高半部银行、宽语义校验与两阶段提交。
use super::*;
use crate::{recovery::Location, state::Frame};

mod permutation;

#[derive(Clone, Copy, Default)]
pub(in crate::backend) struct VectorState {
    pub(in crate::backend) wide: bool,
    pub(in crate::backend) upper_pass: bool,
    commit: bool,
    commit_fp_status: bool,
    commit_flags: bool,
    commit_gpr: Option<u8>,
    narrow_destination: bool,
    instruction_pc: u64,
    next_pc: u64,
    clear_destination: Option<u8>,
    clear_mask: u32,
    pub(in crate::backend) memory_offset: u8,
    used: u32,
    preserve: u32,
    destination: Option<u8>,
    destination_slot: u8,
}

impl VectorState {
    fn narrow(isa: Isa, instruction: &Instruction, destination: Option<u8>) -> Self {
        Self {
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc_for(isa),
            clear_destination: destination,
            memory_offset: 16,
            ..Self::default()
        }
    }

    fn zero_upper(isa: Isa, instruction: &Instruction, all: bool) -> Self {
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

    fn wide(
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
        let memory_offset = match operation {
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
        };
        let preserve = match operation {
            VectorOp::Widen {
                source: VectorSource::Register(source),
                ..
            }
            | VectorOp::Broadcast {
                source: VectorSource::Register(source),
                ..
            }
            | VectorOp::PackedConvert {
                kind: VectorPackedConvert::SinglesToDoubles | VectorPackedConvert::DwordsToDoubles,
                source: VectorSource::Register(source),
                ..
            } => 1 << source,
            _ => 0,
        };
        let commit_fp_status = match operation {
            VectorOp::PackedConvert { kind, .. } => match kind {
                VectorPackedConvert::DwordsToSingles | VectorPackedConvert::DwordsToDoubles => {
                    !fast_round.integer_to_float()
                }
                VectorPackedConvert::SinglesToDoubles => !fast_nan,
                VectorPackedConvert::DoublesToSingles => {
                    !(fast_nan && fast_round.float_to_integer())
                }
            },
            VectorOp::ToPackedInteger { .. } | VectorOp::Round { .. } => {
                !fast_round.float_to_integer()
            }
            VectorOp::FpBinary { .. } | VectorOp::Predicate { .. } => !fast_nan,
            VectorOp::FpUnary { kind, .. } => kind != VectorFpUnary::Reciprocal && !fast_nan,
            _ => false,
        };
        let narrow_destination = matches!(
            operation,
            VectorOp::PackedConvert {
                kind: VectorPackedConvert::DoublesToSingles,
                ..
            } | VectorOp::ToPackedInteger {
                from: Width::Double,
                ..
            }
        );
        Ok(Self {
            wide: true,
            upper_pass: false,
            commit: false,
            commit_fp_status,
            commit_flags: matches!(operation, VectorOp::Test { .. }),
            commit_gpr: match operation {
                VectorOp::Mask {
                    destination: Register::Gpr(destination @ 0..=15),
                    ..
                } => Some(destination),
                _ => None,
            },
            narrow_destination,
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc_for(isa),
            clear_destination: None,
            clear_mask: 0,
            memory_offset,
            used,
            preserve,
            destination,
            destination_slot,
        })
    }

    fn wide_memory(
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

impl Compiler {
    pub(in crate::backend) fn vector_vex(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
        wide: bool,
    ) -> Result<(), CompileError> {
        if wide {
            self.vector_state = VectorState::wide(
                self.isa,
                instruction,
                operation,
                self.x64_fast_nan,
                self.x64_fast_round,
            )?;
            let used = self.vector_state.used;
            // 先把活跃的硬件 v0..v15 溢出到 Frame.q[index]，确保后续 preserve 读取与故障恢复读取最新值。
            for index in vector_indices(used) {
                self.vector_frame_access(index, index, false);
            }
            self.recovery_base.saved_vectors |= used;
            self.sync_recovery_base();
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            self.vector(instruction, operation)?;
            if !matches!(
                operation,
                VectorOp::PermuteWithin { .. }
                    | VectorOp::Permute32 { .. }
                    | VectorOp::Permute64 { .. }
                    | VectorOp::Permute128 { .. }
                    | VectorOp::Insert128 { .. }
            ) {
                self.vector_upper_prepare()?;
                self.vector_state.upper_pass = true;
                let operation = match operation {
                    VectorOp::Binary {
                        kind: VectorBinary::BlendImmediate { width, control },
                        destination,
                        left,
                        right,
                    } if width != Width::Half => VectorOp::Binary {
                        kind: VectorBinary::BlendImmediate {
                            width,
                            control: control >> (128 / width.bits()),
                        },
                        destination,
                        left,
                        right,
                    },
                    VectorOp::Shuffle {
                        kind: kind @ (VectorShuffle::PackedDoubles | VectorShuffle::Qwords),
                        destination,
                        left,
                        source,
                        control,
                    } => VectorOp::Shuffle {
                        kind,
                        destination,
                        left,
                        source,
                        control: control >> 2,
                    },
                    other => other,
                };
                self.vector(instruction, operation)?;
            }
            self.vector_upper_finish(instruction)?;
        } else {
            self.vector_state =
                VectorState::narrow(self.isa, instruction, vector_destination(operation));
            self.vector(instruction, operation)?;
            if let Some(destination) = self.vector_state.clear_destination {
                self.vector_zero(16);
                self.vector_frame_access(16, 16 + destination, false);
                self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            }
        }
        self.vector_state = VectorState::default();
        Ok(())
    }

    fn vector_upper_prepare(&mut self) -> Result<(), CompileError> {
        let used = self.vector_state.used;
        for (slot, index) in vector_indices(used).enumerate() {
            let slot = slot as u8;
            self.vector_move(28 + slot, index, SimdWidth::Quad)?;
            let frame_slot = if self.vector_state.preserve & (1 << index) != 0 {
                index
            } else {
                16 + index
            };
            self.vector_frame_access(index, frame_slot, true);
        }
        Ok(())
    }

    fn vector_upper_finish(&mut self, instruction: &Instruction) -> Result<(), CompileError> {
        let used = self.vector_state.used;
        if let Some(destination) = self.vector_state.destination {
            let slot = self.vector_state.destination_slot;
            if self.vector_state.narrow_destination {
                // VCVTPD2PS/VCVTPD2DQ/VCVTTPD2DQ 256 位输出落在 xmm[127:0]（高 2 lane 在 [127:64]）并清零 ymm[255:128]。
                self.vector_insert(28 + slot, 1, destination, 0, 3);
                self.vector_zero(u32::from(24 + slot));
            } else {
                self.vector_move(24 + slot, destination, SimdWidth::Quad)?;
            }
        }
        for (slot, index) in vector_indices(used).enumerate() {
            self.vector_move(index, 28 + slot as u8, SimdWidth::Quad)?;
        }
        self.recovery_base.saved_vectors &= !used;
        self.recovery_base.fpcr = None;
        self.sync_recovery_base();
        self.vector_state.commit = true;
        if self.vector_state.commit_flags {
            self.vector_commit_flags(instruction);
        }
        if let Some(destination) = self.vector_state.commit_gpr {
            dynasm!(self.code; .arch aarch64; mov W(destination), w25);
        }
        if let Some(destination) = self.vector_state.destination {
            let source = 24 + self.vector_state.destination_slot;
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(VectorCompletion::FpResult {
                    destination: 16 + destination,
                    source,
                    status: if self.vector_state.commit_fp_status {
                        Location::Hardware(16)
                    } else {
                        Location::Constant(0)
                    },
                })),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), layout, false);
            if self.vector_state.commit_fp_status {
                self.vector_fp_status_commit();
            }
            self.vector_frame_access(source, 16 + destination, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_vex_memory(
        &mut self,
        instruction: &Instruction,
        operation: &Operation,
    ) -> Result<(), CompileError> {
        let &Operation::VexMemory {
            direction,
            register,
            address,
            width,
            aligned,
            wide,
        } = operation
        else {
            return Err(CompileError::Unsupported("VEX vector memory form"));
        };
        if wide && width != SimdWidth::Quad {
            return Err(CompileError::Unsupported("256-bit scalar vector memory"));
        }
        self.vector_state = if wide {
            VectorState::wide_memory(self.isa, instruction, direction, register)
        } else {
            VectorState::narrow(
                self.isa,
                instruction,
                (direction == MemoryDirection::Load).then_some(register),
            )
        };
        let lowered = Instruction {
            operation: Operation::SimdMemory {
                direction,
                registers: SimdRegisters::Single(register),
                address: MemoryAddress::Offset(address),
                width,
                aligned,
            },
            ..*instruction
        };
        if wide {
            let used = self.vector_state.used;
            for index in vector_indices(used) {
                self.vector_frame_access(index, index, false);
            }
            self.recovery_base.saved_vectors |= used;
            self.sync_recovery_base();
            self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            self.x64_vector_memory(&lowered)?;
            self.vector_upper_prepare()?;
            self.vector_state.upper_pass = true;
            self.x64_vector_memory(&lowered)?;
            self.vector_upper_finish(instruction)?;
        } else {
            self.x64_vector_memory(&lowered)?;
            if direction == MemoryDirection::Load {
                self.vector_zero(16);
                self.vector_frame_access(16, 16 + register, false);
                self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
            }
        }
        self.vector_state = VectorState::default();
        Ok(())
    }

    pub(in crate::backend) fn x64_zero_upper(&mut self, instruction: &Instruction, all: bool) {
        self.vector_state = VectorState::zero_upper(self.isa, instruction, all);
        self.vector_zero(16);
        let count = if self.isa == Isa::X86 { 8u8 } else { 16u8 };
        for index in 0..count {
            if all {
                self.vector_zero(u32::from(index));
            }
            self.vector_frame_access(16, 16 + index, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        self.vector_state = VectorState::default();
    }

    pub(in crate::backend) fn vector_frame_access(&mut self, register: u8, slot: u8, load: bool) {
        let offset = Frame::Q + u32::from(slot) * 16;
        self.code.push_u32(
            (if load { 0x3dc0_0000 } else { 0x3d80_0000 })
                | ((offset / 16) << 10)
                | (28 << 5)
                | u32::from(register),
        );
    }

    pub(in crate::backend) fn vector_ext(
        &mut self,
        destination: u8,
        left: u8,
        right: u8,
        bytes: u8,
    ) {
        self.code.push_u32(
            0x6e00_0000
                | (u32::from(bytes) << 11)
                | (u32::from(right) << 16)
                | (u32::from(left) << 5)
                | u32::from(destination),
        );
    }
}

fn vector_indices(mut used: u32) -> impl Iterator<Item = u8> {
    core::iter::from_fn(move || {
        (used != 0).then(|| {
            let index = used.trailing_zeros() as u8;
            used &= used - 1;
            index
        })
    })
}

fn vector_destination(operation: VectorOp) -> Option<u8> {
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
        VectorOp::MaskMemory { .. }
        | VectorOp::Shift { .. }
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
        VectorOp::Predicate { scalar, .. }
        | VectorOp::Round { scalar, .. }
        | VectorOp::FpBinary { scalar, .. } => !scalar,
        VectorOp::FpUnary { kind, .. } => !matches!(kind, VectorFpUnary::ScalarSquareRoot(_)),
        _ => false,
    }
}
