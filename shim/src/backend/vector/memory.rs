//! x64向量访存的旧目标保留、对齐异常和真实提交点。
use super::*;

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
            ordering: Ordering::X64Tso,
            aligned,
        } = instruction.operation
        else {
            return Err(CompileError::Unsupported("x64 vector memory form"));
        };
        self.vector_index(register)?;
        if !matches!(width, SimdWidth::Word | SimdWidth::Double | SimdWidth::Quad) {
            return Err(CompileError::Unsupported("x64 vector transfer width"));
        }
        if !self.vector_address(instruction, address, width.bytes(), aligned)? {
            return Ok(());
        }
        match direction {
            MemoryDirection::Load => {
                self.vector_load(instruction, width);
                self.vector_capture(
                    instruction,
                    VectorCompletion::Move {
                        destination: register,
                        source: 16,
                    },
                );
                self.vector_move(register, 16, SimdWidth::Quad)?;
            }
            MemoryDirection::Store => {
                self.x64_write_probe(instruction, width.bytes(), false);
                dynasm!(self.code; .arch aarch64; dmb ish);
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                let word = match width {
                    SimdWidth::Word => 0xbd00_0200,
                    SimdWidth::Double => 0xfd00_0200,
                    SimdWidth::Quad => 0x3d80_0200,
                    _ => unreachable!("validated transfer width"),
                };
                self.code.push_u32(word | u32::from(register));
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; dmb ish);
            }
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(super) fn vector_address(
        &mut self,
        instruction: &Instruction,
        address: Address,
        bytes: u8,
        aligned: bool,
    ) -> Result<bool, CompileError> {
        if !self.x64_memory_address(instruction, address, bytes)? {
            return Ok(false);
        }
        if aligned {
            if let Some(value) = address.constant() {
                if !value.is_multiple_of(u64::from(bytes)) {
                    self.exit(
                        ExitKind::X64GeneralProtection,
                        Value::Immediate(instruction.pc),
                        instruction.length,
                    )?;
                    return Ok(false);
                }
            } else {
                // 窗口基址按32字节对齐，平移保留SSE的自然对齐条件。
                let fault = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
                self.code
                    .push_u32(0x9240_0000 | ((bytes.trailing_zeros() - 1) << 10) | (16 << 5) | 17);
                self.zero_condition(17, true, true, fault);
            }
        }
        Ok(true)
    }

    pub(super) fn vector_load(&mut self, instruction: &Instruction, width: SimdWidth) {
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        let word = match width {
            SimdWidth::Word => 0xbd40_0210,
            SimdWidth::Double => 0xfd40_0210,
            SimdWidth::Quad => 0x3dc0_0210,
            _ => unreachable!("validated transfer width"),
        };
        self.code.push_u32(word);
    }

    pub(super) fn vector_capture(
        &mut self,
        instruction: &Instruction,
        completion: VectorCompletion,
    ) {
        let layout = self.layout(Layout {
            complete_vector: Some(completion),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
    }
}
