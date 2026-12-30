//! VEX 高半部银行、宽语义校验与两阶段提交。
use super::*;
use crate::{recovery::Location, state::Frame};

mod permutation;
mod state;

pub(in crate::backend) use state::VectorState;
use state::{vector_destination, vector_indices};

impl Compiler {
    pub(in crate::backend) fn vector_vex(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
        wide: bool,
    ) -> Result<(), CompileError> {
        // 精确 FMA3 与精确 VCVTPH2PS 走单次冷 Helper 调用（避免双阶段期间破坏 v24..v31）。
        if !self.x64_fast_nan {
            match operation {
                VectorOp::Fma {
                    kind,
                    order,
                    destination,
                    second,
                    third,
                    width,
                    scalar,
                } => {
                    return self.vector_fma_precise(
                        instruction,
                        kind,
                        order,
                        destination,
                        second,
                        third,
                        width,
                        scalar,
                        wide && !scalar,
                    );
                }
                VectorOp::PackedConvert {
                    destination,
                    source,
                    kind: VectorPackedConvert::HalfsToSingles,
                } => {
                    return self.vector_f16_unpack_precise(instruction, destination, source, wide);
                }
                _ => {}
            }
        }
        if wide {
            self.vector_vex_wide(instruction, operation)?;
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

    fn vector_vex_wide(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
    ) -> Result<(), CompileError> {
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
            let upper_op = upper_pass_operation(operation);
            self.vector(instruction, upper_op)?;
        }
        self.vector_upper_finish(instruction)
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

fn upper_pass_operation(operation: VectorOp) -> VectorOp {
    match operation {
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
        VectorOp::Binary {
            kind: VectorBinary::MultipleSumAbsoluteDifference(control),
            destination,
            left,
            right,
        } => VectorOp::Binary {
            kind: VectorBinary::MultipleSumAbsoluteDifference(control >> 3),
            destination,
            left,
            right,
        },
        other => other,
    }
}
