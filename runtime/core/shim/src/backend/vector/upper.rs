//! VEX 高半部银行、宽语义校验与两阶段提交。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm 动态寄存器包装展开为宏所需的同类型 Into，不能用普通 Rust 语法替代"
)]
use super::*;
use crate::state::Frame;

mod permutation;

#[derive(Clone, Copy, Default)]
pub(in crate::backend) struct VectorState {
    pub(in crate::backend) wide: bool,
    pub(in crate::backend) upper_pass: bool,
    commit: bool,
    commit_fp_status: bool,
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
    fn narrow(instruction: &Instruction, destination: Option<u8>) -> Self {
        Self {
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc(),
            clear_destination: destination,
            memory_offset: 16,
            ..Self::default()
        }
    }

    fn zero_upper(instruction: &Instruction, all: bool) -> Self {
        Self {
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc(),
            clear_mask: if all { u32::MAX } else { 0xffff_0000 },
            memory_offset: 16,
            ..Self::default()
        }
    }

    fn wide(instruction: &Instruction, operation: VectorOp) -> Result<Self, CompileError> {
        if !wide_supported(operation) {
            return Err(CompileError::Unsupported("256-bit vector operation"));
        }
        let destination = vector_destination(operation);
        let mut used = vector_usage(operation)?;
        if let Some(destination) = destination {
            used |= 1 << destination;
        }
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
            VectorOp::Broadcast { .. } => 0,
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
        Ok(Self {
            wide: true,
            upper_pass: false,
            commit: false,
            commit_fp_status: matches!(
                operation,
                VectorOp::PackedConvert { .. } | VectorOp::ToPackedInteger { .. }
            ),
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc(),
            clear_destination: None,
            clear_mask: 0,
            memory_offset,
            used,
            preserve,
            destination,
            destination_slot,
        })
    }

    fn wide_memory(instruction: &Instruction, direction: MemoryDirection, register: u8) -> Self {
        Self {
            wide: true,
            instruction_pc: instruction.pc,
            next_pc: instruction.next_pc(),
            memory_offset: 16,
            used: 1 << register,
            destination: (direction == MemoryDirection::Load).then_some(register),
            destination_slot: 0,
            ..Self::default()
        }
    }

    /// 非 VEX 的普通 SSE 指令：没有高半部清除或两阶段提交，最后一条写入即提交。
    pub(in crate::backend) fn legacy(&self) -> bool {
        !self.wide && self.clear_destination.is_none() && self.clear_mask == 0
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

fn vector_bit(register: u8) -> Result<u32, CompileError> {
    if register >= 32 {
        return Err(CompileError::Register);
    }
    Ok(1 << register)
}

fn vector_source_mask(source: VectorSource) -> Result<u32, CompileError> {
    match source {
        VectorSource::Register(register) => vector_bit(register),
        VectorSource::Memory { .. } => Ok(0),
    }
}

fn vector_usage(operation: VectorOp) -> Result<u32, CompileError> {
    match operation {
        VectorOp::Shift {
            destination,
            left,
            count,
            ..
        } => {
            let mut mask = vector_bit(destination)? | vector_bit(left)?;
            if let VectorCount::Source(source) | VectorCount::Lanes(source) = count {
                mask |= vector_source_mask(source)?;
            }
            Ok(mask)
        }
        VectorOp::Move {
            destination,
            source,
            ..
        } => Ok(vector_bit(destination)? | vector_bit(source)?),
        VectorOp::Permute32 {
            destination,
            indices,
            source,
        }
        | VectorOp::PermuteWithin {
            destination,
            indices,
            source,
            ..
        } => Ok(vector_bit(destination)? | vector_bit(indices)? | vector_source_mask(source)?),
        VectorOp::PackedConvert {
            destination,
            source,
            ..
        }
        | VectorOp::Broadcast {
            destination,
            source,
            ..
        }
        | VectorOp::Duplicate {
            destination,
            source,
            ..
        }
        | VectorOp::Permute64 {
            destination,
            source,
            ..
        }
        | VectorOp::ToPackedInteger {
            destination,
            source,
            ..
        }
        | VectorOp::Widen {
            destination,
            source,
            ..
        }
        | VectorOp::Unary {
            destination,
            source,
            ..
        }
        | VectorOp::CryptoUnary {
            destination,
            source,
            ..
        } => Ok(vector_bit(destination)? | vector_source_mask(source)?),
        VectorOp::Permute128 {
            destination,
            left,
            right,
            ..
        }
        | VectorOp::Insert128 {
            destination,
            left,
            right,
            ..
        }
        | VectorOp::FpBinary {
            destination,
            left,
            right,
            ..
        }
        | VectorOp::DotProduct {
            destination,
            left,
            right,
            ..
        }
        | VectorOp::Binary {
            destination,
            left,
            right,
            ..
        }
        | VectorOp::CryptoBinary {
            destination,
            left,
            right,
            ..
        } => Ok(vector_bit(destination)? | vector_bit(left)? | vector_source_mask(right)?),
        VectorOp::Extract128 {
            destination,
            source,
            ..
        } => {
            let dst = match destination {
                VectorDestination::Register(register) => vector_bit(register)?,
                VectorDestination::Memory(_) => 0,
            };
            Ok(dst | vector_bit(source)?)
        }
        VectorOp::ScalarInsert {
            destination,
            left,
            source,
            ..
        }
        | VectorOp::InsertLane {
            destination,
            left,
            source,
            ..
        } => Ok(vector_bit(destination)? | vector_bit(left)? | vector_bit(source)?),
        VectorOp::Convert {
            destination,
            left,
            source,
            ..
        }
        | VectorOp::Shuffle {
            destination,
            left,
            source,
            ..
        }
        | VectorOp::FpUnary {
            destination,
            left,
            source,
            ..
        }
        | VectorOp::Round {
            destination,
            left,
            source,
            ..
        } => Ok(vector_bit(destination)? | vector_bit(left)? | vector_source_mask(source)?),
        VectorOp::ToInteger { source, .. } => vector_source_mask(source),
        VectorOp::FromGeneral { destination, .. } => vector_bit(destination),
        VectorOp::InsertGeneral {
            destination, left, ..
        }
        | VectorOp::FromInteger {
            destination, left, ..
        } => Ok(vector_bit(destination)? | vector_bit(left)?),
        VectorOp::ExtractGeneral { source, .. }
        | VectorOp::ToGeneral { source, .. }
        | VectorOp::Mask { source, .. } => vector_bit(source),
        VectorOp::Compare { left, right, .. }
        | VectorOp::Predicate { left, right, .. }
        | VectorOp::MinMax { left, right, .. }
        | VectorOp::Test { left, right } => Ok(vector_bit(left)? | vector_source_mask(right)?),
        VectorOp::MaskMemory { register, mask, .. } => {
            Ok(vector_bit(register)? | vector_bit(mask)?)
        }
        VectorOp::PartialMemory { register, left, .. } => {
            Ok(vector_bit(register)? | vector_bit(left)?)
        }
        VectorOp::Select {
            destination,
            left,
            right,
            mask,
            ..
        } => Ok(vector_bit(destination)?
            | vector_bit(left)?
            | vector_bit(mask)?
            | vector_source_mask(right)?),
        VectorOp::Hash {
            destination,
            left,
            right,
            third,
            ..
        } => {
            let mut mask =
                vector_bit(destination)? | vector_bit(left)? | vector_source_mask(right)?;
            if let Some(third) = third {
                mask |= vector_bit(third)?;
            }
            Ok(mask)
        }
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
            self.vector_state = VectorState::wide(instruction, operation)?;
            let used = self.vector_state.used;
            self.recovery_base.saved_vectors |= used;
            self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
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
                    } => VectorOp::Binary {
                        kind: VectorBinary::BlendImmediate {
                            width,
                            control: control >> (128 / width.bits()),
                        },
                        destination,
                        left,
                        right,
                    },
                    other => other,
                };
                self.vector(instruction, operation)?;
            }
            self.vector_upper_finish(instruction)?;
        } else {
            self.vector_state = VectorState::narrow(instruction, vector_destination(operation));
            self.vector(instruction, operation)?;
            if let Some(destination) = self.vector_state.clear_destination {
                self.vector_zero(16);
                self.vector_frame_access(16, 16 + destination, false);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
            self.vector_move(24 + slot, destination, SimdWidth::Quad)?;
        }
        for (slot, index) in vector_indices(used).enumerate() {
            self.vector_move(index, 28 + slot as u8, SimdWidth::Quad)?;
        }
        self.recovery_base.saved_vectors &= !used;
        self.recovery_base.fpcr = None;
        self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
        self.vector_state.commit = true;
        if self.vector_state.commit_fp_status {
            self.vector_fp_status_commit();
        }
        if let Some(destination) = self.vector_state.destination {
            let source = 24 + self.vector_state.destination_slot;
            let layout = self.layout(Layout {
                complete_vector: Some(Box::new(VectorCompletion::Move {
                    destination: 16 + destination,
                    source,
                })),
                ..Layout::default()
            });
            self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
            self.vector_frame_access(source, 16 + destination, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
            VectorState::wide_memory(instruction, direction, register)
        } else {
            VectorState::narrow(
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
            self.recovery_base.saved_vectors |= used;
            self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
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
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
        }
        self.vector_state = VectorState::default();
        Ok(())
    }

    pub(in crate::backend) fn x64_zero_upper(&mut self, instruction: &Instruction, all: bool) {
        self.vector_state = VectorState::zero_upper(instruction, all);
        for index in 0..16u8 {
            if all {
                self.vector_zero(u32::from(index));
            }
            self.vector_zero(16);
            self.vector_frame_access(16, 16 + index, false);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
