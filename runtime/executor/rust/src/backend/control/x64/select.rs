//! SETcc/CMOVcc 的条件提交；不修改延迟 RFLAGS 记录。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_set(
        &mut self,
        instruction: &Instruction,
        condition: u8,
        destination: Operand,
    ) -> Result<(), CompileError> {
        if let Some(native) = self.x64_known_native_condition(condition) {
            return self.x64_set_native(instruction, native, destination);
        }
        let yes = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.condition(Condition::X64(condition), yes)?;
        match destination {
            Operand::Value(Value::Register(register)) => {
                self.write(register, 31, Width::Byte)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; b =>done; =>yes);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                self.constant(17, 1);
                self.write(register, 17, Width::Byte)?;
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
            Operand::Memory(address) => {
                dynasm!(self.code; .arch aarch64; mov x23, xzr; b =>done; =>yes);
                self.constant(23, 1);
                self.code.dynamic_label(done);
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, 1)? {
                        return Ok(());
                    }
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        Width::Byte,
                        23,
                        0,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, 1)? {
                        return Ok(());
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_x64_store(instruction.pc, Width::Byte, 23, 16);
                    self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                }
            }
            _ => return Err(CompileError::Register),
        }
        Ok(())
    }

    /// 一条 A64 条件能表达时用 CSET 求值，不分支；写回仍是一条字节合并或一次存储。
    fn x64_set_native(
        &mut self,
        instruction: &Instruction,
        native: u8,
        destination: Operand,
    ) -> Result<(), CompileError> {
        // CSET Wd 是 CSINC Wd, WZR, WZR, invert(condition)。
        let value = if matches!(destination, Operand::Memory(_)) {
            23
        } else {
            17
        };
        self.code
            .push_u32(0x1a9f_07e0 | (u32::from(native ^ 1) << 12) | u32::from(value));
        match destination {
            Operand::Value(Value::Register(register)) => {
                self.write(register, value, Width::Byte)?;
            }
            Operand::Memory(address) => {
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, 1)? {
                        return Ok(());
                    }
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        Width::Byte,
                        23,
                        0,
                        Pc::Guest(instruction.next_pc()),
                        0,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, 1)? {
                        return Ok(());
                    }
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_x64_store(instruction.pc, Width::Byte, 23, 16);
                }
            }
            _ => return Err(CompileError::Register),
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    pub(in crate::backend) fn x64_cmov(
        &mut self,
        instruction: &Instruction,
        condition: u8,
        destination: Register,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        if width == Width::Byte {
            return Err(CompileError::Unsupported("x64 CMOVcc width"));
        }
        let (destination, shift) = Self::x64_register_parts(destination)?;
        if shift != 0 {
            return Err(CompileError::Register);
        }
        match source {
            Operand::Value(value) => {
                let source = self.read(value, 23)?;
                if let Some(native) = self.x64_known_native_condition(condition) {
                    return self.x64_cmov_select(instruction, destination, source, width, native);
                }
                let native = self.x64_cmov_predicate(condition)?;
                self.x64_cmov_select(instruction, destination, source, width, native)?;
            }
            Operand::Memory(address) => {
                // 捕获条件供成功读取后的冷恢复；地址形成和 load 都保留 NZCV。
                let native = self.x64_cmov_predicate(condition)?;
                if !self.x64_cmov_load(instruction, destination, address, width)? {
                    return Ok(());
                }
                self.x64_cmov_select(instruction, destination, 23, width, native)?;
            }
        }
        Ok(())
    }

    fn x64_cmov_predicate(&mut self, condition: u8) -> Result<u8, CompileError> {
        if let Some(native) = self.x64_known_native_condition(condition) {
            // CSET X24 是 CSINC X24, XZR, XZR, invert(condition)。
            self.code
                .push_u32(0x9a9f_07f8 | (u32::from(native ^ 1) << 12));
            return Ok(native);
        }
        let yes = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; mov x24, xzr);
        self.condition(Condition::X64(condition), yes)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>yes; mov x24, 1; =>done; cmp x24, 0);
        self.known_flags = None;
        Ok(1)
    }

    fn x64_cmov_load(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        address: Address,
        width: Width,
    ) -> Result<bool, CompileError> {
        let cond_binding = Binding {
            register: Register::Gpr(destination),
            location: Location::X64Conditional {
                predicate: 24,
                value: 23,
                original: destination,
                width,
            },
        };
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(false);
            }
            let cond_layout = self.layout(Layout {
                bindings: vec![cond_binding],
                complete_binary: None,
                ..Layout::default()
            });
            self.x64_soft_mmu_load_ea(
                instruction,
                width,
                23,
                0,
                Pc::Guest(instruction.next_pc()),
                cond_layout,
            );
            return Ok(true);
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(false);
        }
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        self.emit_load(width, 23, 16);
        self.memory_checkpoint(instruction, &[cond_binding]);
        Ok(true)
    }

    fn x64_cmov_select(
        &mut self,
        instruction: &Instruction,
        destination: u8,
        source: u8,
        width: Width,
        condition: u8,
    ) -> Result<(), CompileError> {
        let output = if width == Width::Half {
            23
        } else {
            destination
        };
        // CSEL 直接写 W 目的，保证假条件的 32 位形式同样零扩展。
        let opcode = if width == Width::Double {
            0x9a80_0000
        } else {
            0x1a80_0000
        };
        self.code.push_u32(
            opcode
                | (u32::from(destination) << 16)
                | (u32::from(condition) << 12)
                | (u32::from(source) << 5)
                | u32::from(output),
        );
        if width == Width::Half {
            self.x64_commit(instruction, &[(Register::Gpr(destination), 23, width)])?;
        } else {
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }
}
