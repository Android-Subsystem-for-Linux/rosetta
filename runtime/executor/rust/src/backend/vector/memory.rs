//! x64向量访存的旧目标保留、对齐异常和真实提交点。
use super::*;
use crate::backend::memory::{
    DMB_ISH, DMB_ISHLD, X64SimdOrder, encode_simd_ldapur, encode_simd_stlur,
};

/// 一次 SIMD 访存的寻址字段（见 [`Compiler::simd_transfer`]）。
#[derive(Clone, Copy)]
pub(in crate::backend) struct VectorAccess {
    fields: u32,
    /// `FEAT_LRCPC3` 模式下编码给 SIMD `LDAPUR`/`STLUR` 的 `(rn, simm9)`。
    lrcpc3: Option<(u8, i32)>,
    /// 直接编码的位移与索引按这个字节宽度缩放；x16 形式不缩放。
    scale: Option<u8>,
}

impl VectorAccess {
    /// `[X16]`：[`Compiler::vector_address`] 装入 x16 的映射地址。
    pub(in crate::backend) const MAPPED: Self = Self {
        fields: 0x3900_0000 | (16 << 5),
        lrcpc3: None,
        scale: None,
    };

    /// 以本寻址访问 width 宽的 `register`；直接编码的寻址只能用于编码时的宽度。
    pub(in crate::backend) fn word(self, width: SimdWidth, load: bool, register: u8) -> u32 {
        assert!(
            self.scale.is_none_or(|bytes| bytes == width.bytes()),
            "vector access encoded for another width"
        );
        Compiler::simd_transfer(self.fields, width, load, register)
    }
}

impl Compiler {
    pub(in crate::backend) fn x64_vector_memory(
        &mut self,
        instruction: &Instruction,
    ) -> Result<(), CompileError> {
        let Operation::SimdMemory {
            direction,
            registers: SimdRegisters::Single(register),
            address: MemoryAddress::Offset(address),
            width,
            aligned,
        } = instruction.operation
        else {
            return Err(CompileError::Unsupported("x64 vector memory form"));
        };
        self.vector_index(register)?;
        if !matches!(width, SimdWidth::Word | SimdWidth::Double | SimdWidth::Quad) {
            return Err(CompileError::Unsupported("x64 vector transfer width"));
        }
        let probe_bytes = if self.vector_state.wide && !self.vector_state.upper_pass {
            32
        } else {
            width.bytes()
        };
        let Some(access) = self.vector_access(instruction, address, probe_bytes, aligned)? else {
            return Ok(());
        };
        let soft_mmu = self.is_soft_mmu(instruction.pc);
        match direction {
            // 整寄存器写入（S/D 形式清零其余位）：与全宽 GPR load 相同直接写目的，故障
            // 后整条重做时被完整覆盖；128 位 VEX 随即通过 clear_vectors 清高半部。
            // 256 位 VEX 与 MMX 经 v16 中转再提交。
            MemoryDirection::Load if !self.vector_state.wide && self.mmx_pc.is_none() => {
                if soft_mmu {
                    self.x64_soft_mmu_simd_load_ea(
                        instruction,
                        width,
                        register,
                        0,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_vector_load_word(instruction.pc, width, register, access);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                    if self.x64_simd_order(instruction.pc) == X64SimdOrder::HalfBarrier {
                        self.code.push_u32(DMB_ISHLD);
                    }
                }
            }
            MemoryDirection::Load => {
                self.vector_load(instruction, width, access);
                self.vector_move(register, 16, SimdWidth::Quad)?;
            }
            MemoryDirection::Store => {
                if soft_mmu {
                    self.x64_soft_mmu_simd_store_ea(
                        instruction,
                        width,
                        register,
                        0,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    if self.x64_simd_order(instruction.pc) == X64SimdOrder::HalfBarrier {
                        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                        self.code.push_u32(DMB_ISH);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_vector_store_word(instruction.pc, width, register, access);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(super) fn vector_partial_memory(
        &mut self,
        instruction: &Instruction,
        direction: MemoryDirection,
        register: u8,
        left: u8,
        address: Address,
        high: bool,
    ) -> Result<(), CompileError> {
        let Some(access) = self.vector_access(instruction, address, 8, false)? else {
            return Ok(());
        };
        match direction {
            MemoryDirection::Load => {
                self.vector_load(instruction, SimdWidth::Double, access);
                let output = if left == register {
                    register
                } else {
                    self.vector_move(17, left, SimdWidth::Quad)?;
                    17
                };
                self.code
                    .push_u32(0x6e08_0600 | (u32::from(high) << 20) | u32::from(output));
                if output != register {
                    self.vector_move(register, output, SimdWidth::Quad)?;
                }
            }
            MemoryDirection::Store => {
                self.code
                    .push_u32(0x5e08_0410 | (u32::from(high) << 20) | (u32::from(register) << 5));
                if self.is_soft_mmu(instruction.pc) {
                    self.x64_soft_mmu_simd_store_ea(
                        instruction,
                        SimdWidth::Double,
                        16,
                        0,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    if self.x64_simd_order(instruction.pc) == X64SimdOrder::HalfBarrier {
                        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                        self.code.push_u32(DMB_ISH);
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_vector_store_word(instruction.pc, SimdWidth::Double, 16, access);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
            }
        }
        Ok(())
    }

    pub(in crate::backend) fn vector_address(
        &mut self,
        instruction: &Instruction,
        mut address: Address,
        bytes: u8,
        aligned: bool,
    ) -> Result<bool, CompileError> {
        let (mut bytes, aligned) = if self.mmx_pc.is_some() {
            (8, false)
        } else {
            (bytes, aligned)
        };
        if self.vector_state.upper_pass {
            address.displacement = address
                .displacement
                .wrapping_add(i64::from(self.vector_state.memory_offset));
        } else if self.vector_state.wide && bytes == 16 && self.vector_state.memory_offset == 16 {
            bytes = 32;
        }
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                return Ok(false);
            }
        } else if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(false);
        }
        if aligned {
            if let Some((value, _)) = address.constant() {
                if !value.is_multiple_of(u64::from(bytes)) {
                    self.exit(
                        ExitKind::X64GeneralProtection,
                        Value::Immediate(instruction.pc),
                        instruction.length,
                    )?;
                    return Ok(false);
                }
            } else {
                self.x64_alignment(instruction, bytes);
            }
        }
        Ok(true)
    }

    /// bytes 宽的一次 SIMD 访存的寻址；None 表示已发射原指令的异常。不检查对齐的
    /// 128 位以内访存与整数访存相同直接编码进访存指令，其余经
    /// [`Self::vector_address`] 使用 x16。
    pub(in crate::backend) fn vector_access(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u8,
        aligned: bool,
    ) -> Result<Option<VectorAccess>, CompileError> {
        if self.is_soft_mmu(instruction.pc)
            || aligned
            || self.mmx_pc.is_some()
            || self.vector_state.wide
        {
            return Ok(self
                .vector_address(instruction, address, bytes, aligned)?
                .then_some(VectorAccess::MAPPED));
        }
        if self.x64_constant_fault(instruction, address, u16::from(bytes))? {
            return Ok(None);
        }
        if self.x64_simd_order(instruction.pc) == X64SimdOrder::Lrcpc3 {
            let (rn, simm9) = self.x64_simd_unscaled_address(instruction, address, bytes)?;
            return Ok(Some(VectorAccess {
                fields: 0x3900_0000 | (u32::from(rn) << 5),
                lrcpc3: Some((rn, simm9)),
                scale: None,
            }));
        }
        let fields = self.x64_simd_address(instruction, address, bytes)?;
        Ok(Some(VectorAccess {
            fields,
            lrcpc3: None,
            scale: Some(bytes),
        }))
    }

    /// 以 `access` 寻址读入 v16；读完后立即切回非访存点，未提交架构状态前按本指令重启。
    pub(in crate::backend) fn vector_load(
        &mut self,
        instruction: &Instruction,
        width: SimdWidth,
        access: VectorAccess,
    ) {
        let width = if self.mmx_pc.is_some() {
            SimdWidth::Double
        } else {
            width
        };
        if self.is_soft_mmu(instruction.pc) {
            self.x64_soft_mmu_simd_load_ea(instruction, width, 16, 0, Pc::Guest(instruction.pc), 0);
            return;
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.emit_vector_load_word(instruction.pc, width, 16, access);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if self.x64_simd_order(instruction.pc) == X64SimdOrder::HalfBarrier {
            self.code.push_u32(DMB_ISHLD);
        }
    }

    fn emit_vector_load_word(
        &mut self,
        pc: u64,
        width: SimdWidth,
        register: u8,
        access: VectorAccess,
    ) {
        match self.x64_simd_order(pc) {
            X64SimdOrder::Plain | X64SimdOrder::HalfBarrier => {
                self.code.push_u32(access.word(width, true, register));
            }
            X64SimdOrder::Lrcpc3 => {
                let (rn, simm9) = access.lrcpc3.unwrap_or((16, 0));
                self.code
                    .push_u32(encode_simd_ldapur(width, simm9, register, rn));
            }
        }
    }

    fn emit_vector_store_word(
        &mut self,
        pc: u64,
        width: SimdWidth,
        register: u8,
        access: VectorAccess,
    ) {
        match self.x64_simd_order(pc) {
            X64SimdOrder::Plain | X64SimdOrder::HalfBarrier => {
                self.code.push_u32(access.word(width, false, register));
            }
            X64SimdOrder::Lrcpc3 => {
                let (rn, simm9) = access.lrcpc3.unwrap_or((16, 0));
                self.code
                    .push_u32(encode_simd_stlur(width, simm9, register, rn));
            }
        }
    }
}
