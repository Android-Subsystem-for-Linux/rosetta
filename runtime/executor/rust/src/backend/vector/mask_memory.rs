//! AVX 掩码读写的逐 lane 故障抑制、结果组装与部分存储提交。
use super::*;
use dynasmrt::DynasmLabelApi;

impl Compiler {
    pub(super) fn vector_mask_memory(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        register: u8,
        mask: u8,
        address: Address,
        width: Width,
    ) -> Result<(), CompileError> {
        if !matches!(width, Width::Word | Width::Double) {
            return Err(CompileError::Unsupported("masked vector element width"));
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if direction == MemoryDirection::Load {
            self.vector_zero(18);
        }
        let size = if width == Width::Word { 2 } else { 3 };
        for lane in 0..16 / (width.bits() / 8) {
            self.vector_insert(16, 0, mask, lane, size);
            let skip = self.code.new_dynamic_label();
            if width == Width::Word {
                dynasm!(self.code; .arch aarch64; fmov w17, s16; tbz w17, 31, =>skip);
            } else {
                dynasm!(self.code; .arch aarch64; fmov x17, d16; tbz x17, 63, =>skip);
            }
            let mut lane_address = address;
            lane_address.displacement = lane_address
                .displacement
                .wrapping_add(i64::from(lane * (width.bits() / 8)));
            if !self.vector_address(instruction, lane_address, width.bits() / 8, false)? {
                self.code.dynamic_label(skip);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                continue;
            }
            match direction {
                MemoryDirection::Load => {
                    self.vector_load(
                        instruction,
                        if width == Width::Word {
                            SimdWidth::Word
                        } else {
                            SimdWidth::Double
                        },
                        VectorAccess::MAPPED,
                    );
                    self.vector_insert(18, lane, 16, 0, size);
                }
                MemoryDirection::Store => {
                    self.vector_insert(16, 0, register, lane, size);
                    if self.is_soft_mmu(instruction.pc) {
                        let simd_width = if width == Width::Word {
                            SimdWidth::Word
                        } else {
                            SimdWidth::Double
                        };
                        self.x64_soft_mmu_simd_store_ea(
                            instruction,
                            simd_width,
                            16,
                            0,
                            Pc::Guest(instruction.pc),
                            0,
                        );
                    } else {
                        self.x64_write_probe(instruction, width.bits() / 8, false);
                        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                        let simd_width = if width == Width::Word {
                            SimdWidth::Word
                        } else {
                            SimdWidth::Double
                        };
                        self.emit_x64_simd_store(instruction.pc, simd_width, 16, 16);
                        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                    }
                }
            }
            self.code.dynamic_label(skip);
        }
        if direction == MemoryDirection::Load {
            self.vector_move(register, 18, SimdWidth::Quad)?;
        }
        if !self.vector_state.wide {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }
}
