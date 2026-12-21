//! 普通 x64 栈操作的访存与寄存器提交；x23只保存本指令捕获的数据。
use super::*;

// CPL3 且 IOPL<3：IF、IOPL、VM、VIF、VIP 与保留位保持原值，RF 总是清零。
const POP_FLAGS: u64 = 0x0024_4dd5;
const RESUME_FLAG: u64 = 1 << 16;

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_push(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let bytes = self.x64_stack_bytes(instruction, width)?;
        if let Operand::Memory(address) = source {
            if !self.x64_memory_address(instruction, address, bytes)? {
                return Ok(());
            }
            self.x64_stack_read(instruction, bytes);
        }
        let data = match source {
            Operand::Memory(_) => 23,
            Operand::Value(Value::Immediate(value)) => {
                self.read(Value::Immediate(value & width.mask()), 17)?
            }
            // PUSH RSP 存入递减之前的值。
            Operand::Value(Value::Register(Register::Gpr(4))) => {
                dynasm!(self.code; .arch aarch64; mov x17, x4);
                17
            }
            Operand::Value(value) => self.read(value, 17)?,
        };
        self.x64_stack_push(instruction, bytes, data);
        Ok(())
    }

    pub(in crate::backend) fn x64_pop(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let bytes = self.x64_stack_bytes(instruction, width)?;
        match destination {
            Operand::Value(Value::Register(register @ Register::Gpr(0..=15))) => {
                self.x64_pop_register(instruction, register, width, 4)
            }
            Operand::Memory(mut address) => {
                self.x64_stack_top();
                self.x64_stack_read(instruction, bytes);
                // RSP不能作为SIB索引；位移合并在32位截断与FS/GS叠加以前进行。
                if address.base == Value::Register(Register::Gpr(4)) {
                    address.displacement = address.displacement.wrapping_add(i64::from(bytes));
                }
                if !self.x64_memory_address(instruction, address, bytes)? {
                    return Ok(());
                }
                self.x64_stack_store(instruction, bytes, 23);
                self.x64_stack_checkpoint(
                    instruction,
                    Binding {
                        register: Register::Gpr(4),
                        location: Location::Displaced {
                            hardware: 4,
                            delta: i64::from(bytes),
                        },
                    },
                );
                dynasm!(self.code; .arch aarch64; add x4, x4, u32::from(bytes));
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                Ok(())
            }
            _ => Err(CompileError::Register),
        }
    }

    pub(in crate::backend) fn x64_push_flags(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        let bytes = self.x64_stack_bytes(instruction, width)?;
        let materialized = self.code.new_dynamic_label();
        self.zero_condition(22, false, false, materialized);
        // 正常冷边界已有唯一物化实现；从原 PC 重入后走下面的直接路径。
        self.exit(ExitKind::Fallthrough, Value::Immediate(instruction.pc), 0)?;
        self.code.dynamic_label(materialized);
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.load64(23, Frame::FLAGS);
        self.x64_stack_push(instruction, bytes, 23);
        Ok(())
    }

    pub(in crate::backend) fn x64_pop_flags(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        let bytes = self.x64_stack_bytes(instruction, width)?;
        self.x64_stack_top();
        self.x64_stack_read(instruction, bytes);
        let writable = if width == Width::Half {
            POP_FLAGS & 0xffff
        } else {
            POP_FLAGS
        };
        self.load64(24, Frame::FLAGS);
        self.constant(16, writable);
        dynasm!(self.code; .arch aarch64; and x17, x23, x16);
        self.constant(16, !(writable | RESUME_FLAG));
        dynasm!(self.code; .arch aarch64;
            and x24, x24, x16;
            orr x24, x24, x17;
            orr x24, x24, 2;
            add x4, x4, u32::from(bytes)
        );
        let before = self.layout(Layout {
            bindings: [Binding {
                register: Register::Gpr(4),
                location: Location::Displaced {
                    hardware: 4,
                    delta: -i64::from(bytes),
                },
            }]
            .into(),
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), before, false);
        dynasm!(self.code; .arch aarch64;
            mov x19, xzr;
            mov x20, xzr;
            mov x21, xzr;
            mov x22, xzr
        );
        // flags 是旧恢复区间的最后一次写入；之后按新 PC 和零延迟记录恢复。
        self.store64(24, Frame::FLAGS);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        let deferred = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64;
            stp xzr, xzr, [x28, deferred];
            stp xzr, xzr, [x28, deferred + 16]
        );
        self.known_flags = None;
        Ok(())
    }

    pub(in crate::backend) fn x64_leave(
        &mut self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<(), CompileError> {
        self.x64_stack_bytes(instruction, width)?;
        self.x64_pop_register(instruction, Register::Gpr(5), width, 5)
    }

    /// 栈指针由一条指令提交：`ADD x4` 之前未执行，之后只差目的寄存器的写入。
    fn x64_pop_register(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        width: Width,
        base: u8,
    ) -> Result<(), CompileError> {
        let bytes = width.bits() / 8;
        self.checkpoint(Pc::Guest(instruction.pc), 0, true);
        if let Register::Gpr(target @ (0..=3 | 5..=15)) = destination
            && base == 4
            && width == Width::Double
        {
            // LDR Xd, [X27, X4]：与全宽 MOV load 相同直接写目的；RSP 随后一条 ADD 提交。
            self.code
                .push_u32(0xf860_6800 | (4 << 16) | (27 << 5) | u32::from(target));
            self.x64_stack_checkpoint(
                instruction,
                Binding {
                    register: Register::Gpr(4),
                    location: Location::Displaced {
                        hardware: 4,
                        delta: 8,
                    },
                },
            );
            dynasm!(self.code; .arch aarch64; add x4, x4, 8);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        // LDR/LDRH x23, [x27, Xbase]；x23 只是捕获值。
        self.code.push_u32(
            (if bytes == 2 { 0x7860_6800 } else { 0xf860_6800 })
                | (u32::from(base) << 16)
                | (27 << 5)
                | 23,
        );
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        if destination == Register::Gpr(4) {
            if width == Width::Half {
                // 高48位来自推进后的指针，包括低16位的进位。
                dynasm!(self.code; .arch aarch64;
                    add x16, XSP(base), u32::from(bytes);
                    bfi x16, x23, 0, 16;
                    mov x4, x16);
            } else {
                dynasm!(self.code; .arch aarch64; mov x4, x23);
            }
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            return Ok(());
        }
        let Register::Gpr(original) = destination else {
            return Err(CompileError::Register);
        };
        let location = if width == Width::Half {
            Location::Partial {
                hardware: 23,
                original,
                shift: 0,
                width,
            }
        } else {
            Location::Hardware(23)
        };
        dynasm!(self.code; .arch aarch64; add x4, XSP(base), u32::from(bytes));
        self.x64_stack_checkpoint(
            instruction,
            Binding {
                register: destination,
                location,
            },
        );
        self.write(destination, 23, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_stack_checkpoint(&mut self, instruction: &Instruction, binding: Binding) {
        let layout = self.layout(Layout {
            bindings: [binding].into(),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
    }

    fn x64_stack_bytes(&self, instruction: &Instruction, width: Width) -> Result<u8, CompileError> {
        if self.isa != Isa::X64 || !matches!(width, Width::Half | Width::Double) {
            return Err(CompileError::X64Stack {
                isa: self.isa,
                pc: instruction.pc,
                width,
            });
        }
        Ok(width.bits() / 8)
    }
}
