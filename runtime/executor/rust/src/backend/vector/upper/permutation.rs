//! YMM 跨 lane/半部内排列、插入、提取及其源半部读取。
use super::*;

impl Compiler {
    pub(in crate::backend) fn vector_permutation(
        &mut self,
        instruction: &Instruction,
        operation: VectorOp,
    ) -> Result<(), CompileError> {
        if self.vector_state.wide {
            for (slot, index) in vector_indices(self.vector_state.used).enumerate() {
                self.vector_move(28 + slot as u8, index, SimdWidth::Quad)?;
            }
        }
        match operation {
            VectorOp::PermuteWithin {
                destination,
                source,
                indices,
                width,
            } => self.vector_permute_within(destination, source, indices, width, instruction)?,
            VectorOp::Permute32 {
                destination,
                indices,
                source,
            } => self.vector_permute32(destination, indices, source, instruction)?,
            VectorOp::Permute64 {
                destination,
                source,
                control,
            } => self.vector_permute64(destination, source, control, instruction)?,
            VectorOp::Permute128 {
                destination,
                left,
                right,
                control,
            } => {
                self.vector_permute_result(
                    28 + self.vector_state.destination_slot,
                    left,
                    right,
                    control,
                    false,
                    instruction,
                )?;
                self.vector_permute_result(destination, left, right, control, true, instruction)?;
            }
            VectorOp::Insert128 {
                destination,
                left,
                right,
                control,
            } => {
                let temporary = 28 + self.vector_state.destination_slot;
                self.vector_insert_result(temporary, left, right, control, false, instruction)?;
                self.vector_insert_result(destination, left, right, control, true, instruction)?;
            }
            _ => return Err(CompileError::Unsupported("256-bit vector permutation")),
        }
        Ok(())
    }

    fn vector_permute_within(
        &mut self,
        destination: u8,
        source: u8,
        indices: VectorSource,
        width: Width,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        dynasm!(self.code
            ; .arch aarch64
            ; movz x16, 0x0100
            ; movk x16, 0x0302, LSL 16
            ; movz w17, 0x0404
            ; movk w17, 0x0404, LSL 16
            ; dup V(22).S4, w17
        );
        match width {
            Width::Word => {
                dynasm!(self.code
                    ; .arch aarch64
                    ; dup V(21).S4, w16
                    ; movi V(20).S4, 3
                );
            }
            Width::Double => {
                dynasm!(self.code
                    ; .arch aarch64
                    ; movk x16, 0x0504, LSL 32
                    ; movk x16, 0x0706, LSL 48
                    ; dup V(21).D2, x16
                    ; movz x17, 2
                    ; dup V(20).D2, x17
                );
            }
            _ => {
                return Err(CompileError::Unsupported(
                    "variable vector permutation width",
                ));
            }
        }
        for half in 0..if self.vector_state.wide { 2 } else { 1 } {
            let upper = half != 0;
            // 先装索引（vector_half_from_source 内存加载会经 v16 中转），再装源半部到 v16。
            self.vector_half_from_source(17, indices, upper, instruction)?;
            if upper {
                self.vector_frame_access(16, 16 + source, true);
            } else {
                self.vector_move(16, source, SimdWidth::Quad)?;
            }
            dynasm!(self.code
                ; .arch aarch64
                ; and V(17).B16, V(17).B16, V(20).B16
                ; mul V(17).S4, V(17).S4, V(22).S4
            );
            if width == Width::Double {
                self.vector_insert(17, 1, 17, 0, 2);
                self.vector_insert(17, 3, 17, 2, 2);
            }
            dynasm!(self.code
                ; .arch aarch64
                ; add V(17).S4, V(17).S4, V(21).S4
            );
            let output = if upper || !self.vector_state.wide {
                destination
            } else {
                28 + self.vector_state.destination_slot
            };
            dynasm!(self.code
                ; .arch aarch64
                ; tbl V(output).B16, { V(16).B16 * 1 }, V(17).B16
            );
        }
        Ok(())
    }

    fn vector_permute32(
        &mut self,
        destination: u8,
        indices: u8,
        source: VectorSource,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        self.vector_half_from_source(17, source, true, instruction)?;
        self.vector_half_from_source(16, source, false, instruction)?;
        dynasm!(self.code
            ; .arch aarch64
            ; movz x16, 0x0100
            ; movk x16, 0x0302, LSL 16
            ; dup V(21).S4, w16
            ; movz w17, 0x0404
            ; movk w17, 0x0404, LSL 16
            ; dup V(22).S4, w17
            ; movi V(20).S4, 7
        );
        for (control, upper) in [(18, false), (19, true)] {
            if upper {
                self.vector_frame_access(control, 16 + indices, true);
            } else {
                self.vector_move(control, indices, SimdWidth::Quad)?;
            }
            dynasm!(self.code
                ; .arch aarch64
                ; and V(control).B16, V(control).B16, V(20).B16
                ; mul V(control).S4, V(control).S4, V(22).S4
                ; add V(control).S4, V(control).S4, V(21).S4
            );
        }
        for (output, control) in [
            (28 + self.vector_state.destination_slot, 18),
            (destination, 19),
        ] {
            dynasm!(self.code
                ; .arch aarch64
                ; tbl V(output).B16, { V(16).B16 * 2 }, V(control).B16
            );
        }
        Ok(())
    }

    fn vector_permute64(
        &mut self,
        destination: u8,
        source: VectorSource,
        control: u8,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        self.vector_half_from_source(17, source, false, instruction)?;
        self.vector_half_from_source(16, source, true, instruction)?;
        for lane in 0..4u8 {
            let selector = (control >> (lane * 2)) & 3;
            let output = if lane < 2 {
                28 + self.vector_state.destination_slot
            } else {
                destination
            };
            self.vector_insert_lane(
                output,
                if selector < 2 { 17 } else { 16 },
                lane & 1 != 0,
                selector & 1 != 0,
            );
        }
        Ok(())
    }

    fn vector_permute_result(
        &mut self,
        destination: u8,
        left: u8,
        right: VectorSource,
        control: u8,
        upper: bool,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        let control = control >> (u8::from(upper) * 4);
        if control & 8 != 0 {
            self.vector_zero(u32::from(destination));
            return Ok(());
        }
        if control & 2 == 0 {
            if control & 1 != 0 {
                self.vector_frame_access(destination, 16 + left, true);
            } else {
                self.vector_move(destination, left, SimdWidth::Quad)?;
            }
            return Ok(());
        }
        self.vector_half_from_source(destination, right, control & 1 != 0, instruction)
    }

    fn vector_insert_result(
        &mut self,
        destination: u8,
        left: u8,
        source: VectorSource,
        control: u8,
        upper: bool,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        if (control & 1 != 0) == upper {
            self.vector_half_from_source(destination, source, false, instruction)
        } else if upper {
            self.vector_frame_access(destination, 16 + left, true);
            Ok(())
        } else {
            self.vector_move(destination, left, SimdWidth::Quad)
        }
    }

    fn vector_half_from_source(
        &mut self,
        destination: u8,
        source: VectorSource,
        high: bool,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        match source {
            VectorSource::Register(register) => {
                if high {
                    self.vector_frame_access(destination, 16 + register, true);
                    Ok(())
                } else {
                    self.vector_move(destination, register, SimdWidth::Quad)
                }
            }
            VectorSource::Memory { mut address, .. } => {
                if high {
                    address.displacement = address.displacement.wrapping_add(16);
                }
                let Some(access) = self.vector_access(instruction, address, 16, false)? else {
                    return Ok(());
                };
                self.vector_load(instruction, SimdWidth::Quad, access);
                self.vector_move(destination, 16, SimdWidth::Quad)
            }
        }
    }

    pub(in crate::backend) fn vector_extract128(
        &mut self,
        instruction: &Instruction,
        destination: VectorDestination,
        source: u8,
        high: bool,
    ) -> Result<(), CompileError> {
        match destination {
            VectorDestination::Register(destination) => self.vector_half_from_source(
                destination,
                VectorSource::Register(source),
                high,
                instruction,
            ),
            VectorDestination::Memory(address) => {
                self.vector_half_from_source(
                    16,
                    VectorSource::Register(source),
                    high,
                    instruction,
                )?;
                if !self.vector_address(instruction, address, 16, false)? {
                    return Ok(());
                }
                if self.is_soft_mmu(instruction.pc) {
                    self.x64_soft_mmu_simd_store_ea(
                        instruction,
                        SimdWidth::Quad,
                        16,
                        0,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_x64_simd_store(instruction.pc, SimdWidth::Quad, 16, 16);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
                Ok(())
            }
        }
    }
}
