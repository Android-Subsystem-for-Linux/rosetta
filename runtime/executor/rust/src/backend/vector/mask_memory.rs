//! AVX 掩码读写与 SSE2/AVX `MASKMOVDQU`/`VMASKMOVDQU` 的逐 lane 故障抑制与提交。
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
        if width == Width::Byte {
            if direction != MemoryDirection::Store {
                return Err(CompileError::Unsupported("masked byte vector load"));
            }
            return self.vector_mask_byte_store(instruction, register, mask, address);
        }
        let (size, simd_width) = match width {
            Width::Word => (2, SimdWidth::Word),
            Width::Double => (3, SimdWidth::Double),
            _ => return Err(CompileError::Unsupported("masked vector element width")),
        };
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if direction == MemoryDirection::Load {
            self.vector_zero(18);
        }
        let elem_bytes = width.bits() / 8;
        for lane in 0..16 / elem_bytes {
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
                .wrapping_add(i64::from(lane * elem_bytes));
            if !self.vector_address(instruction, lane_address, elem_bytes, false)? {
                self.code.dynamic_label(skip);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                continue;
            }
            match direction {
                MemoryDirection::Load => {
                    self.vector_load(instruction, simd_width, VectorAccess::MAPPED);
                    self.vector_insert(18, lane, 16, 0, size);
                }
                MemoryDirection::Store => {
                    self.vector_insert(16, 0, register, lane, size);
                    if self.is_soft_mmu(instruction.pc) {
                        self.x64_soft_mmu_simd_store_ea(
                            instruction,
                            simd_width,
                            16,
                            0,
                            Pc::Guest(instruction.pc),
                            0,
                        );
                    } else {
                        self.x64_write_probe(instruction, elem_bytes, false);
                        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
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

    /// `MASKMOVDQU` / `VMASKMOVDQU`：按 `mask` 每字节最高位（bit 7）选择性写 `[rDI + lane]`，
    /// 屏蔽字节不访存、不触发缺页；不修改任何向量寄存器或 YMM 高 128 位。
    fn vector_mask_byte_store(
        &mut self,
        instruction: &Instruction,
        register: u8,
        mask: u8,
        address: Address,
    ) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        for lane in 0u8..16 {
            // UMOV W17, V(mask).B[lane]
            self.code
                .push_u32(0x0e01_3c00 | (u32::from(lane) << 17) | (u32::from(mask) << 5) | 17);
            let skip = self.code.new_dynamic_label();
            dynasm!(self.code; .arch aarch64; tbz w17, 7, =>skip);
            let mut lane_address = address;
            lane_address.displacement = lane_address.displacement.wrapping_add(i64::from(lane));
            if !self.vector_address(instruction, lane_address, 1, false)? {
                self.code.dynamic_label(skip);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                continue;
            }
            // UMOV W23, V(register).B[lane]（避开 Soft-MMU 保留的 x16/x17 与影子暂存 x25/x26）
            self.code
                .push_u32(0x0e01_3c00 | (u32::from(lane) << 17) | (u32::from(register) << 5) | 23);
            if self.is_soft_mmu(instruction.pc) {
                self.x64_soft_mmu_store_ea(
                    instruction,
                    Width::Byte,
                    23,
                    0,
                    Pc::Guest(instruction.pc),
                    0,
                );
            } else {
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_x64_store(instruction.pc, Width::Byte, 23, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            }
            self.code.dynamic_label(skip);
        }
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
        Ok(())
    }
}
