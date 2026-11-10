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
        if !self.vector_address(instruction, address, probe_bytes, aligned)? {
            return Ok(());
        }
        match direction {
            // 整寄存器写入（S/D 形式清零其余位）：与全宽 GPR load 相同直接写目的，故障
            // 后整条重做时被完整覆盖。VEX 形式与 MMX 经 v16 捕获再提交。
            MemoryDirection::Load if self.vector_state.legacy() && self.mmx_pc.is_none() => {
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                let word = match width {
                    SimdWidth::Word => 0xbd40_0200,
                    SimdWidth::Double => 0xfd40_0200,
                    SimdWidth::Quad => 0x3dc0_0200,
                    _ => unreachable!("validated transfer width"),
                };
                self.code.push_u32(word | u32::from(register));
            }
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
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                let word = match width {
                    SimdWidth::Word => 0xbd00_0200,
                    SimdWidth::Double => 0xfd00_0200,
                    SimdWidth::Quad => 0x3d80_0200,
                    _ => unreachable!("validated transfer width"),
                };
                self.code.push_u32(word | u32::from(register));
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
        self.vector_index(register)?;
        self.vector_index(left)?;
        if !self.vector_address(instruction, address, 8, false)? {
            return Ok(());
        }
        match direction {
            MemoryDirection::Load => {
                self.vector_load(instruction, SimdWidth::Double);
                self.vector_capture(
                    instruction,
                    VectorCompletion::Insert {
                        destination: register,
                        left,
                        source: 16,
                        high,
                    },
                );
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
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.code.push_u32(0xfd00_0210);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
        } else if self.vector_state.wide && bytes == 16 {
            bytes = 32;
        }
        if !self.x64_memory_address(instruction, address, bytes)? {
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

    pub(in crate::backend) fn vector_load(&mut self, instruction: &Instruction, width: SimdWidth) {
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        let width = if self.mmx_pc.is_some() {
            SimdWidth::Double
        } else {
            width
        };
        let word = match width {
            SimdWidth::Byte => 0x3d40_0210,
            SimdWidth::Half => 0x7d40_0210,
            SimdWidth::Word => 0xbd40_0210,
            SimdWidth::Double => 0xfd40_0210,
            SimdWidth::Quad => 0x3dc0_0210,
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
    }
}
