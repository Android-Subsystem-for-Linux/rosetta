//! 普通 x64 栈操作的访存与寄存器提交；x23只保存本指令捕获的数据。
use super::*;

// CPL3 且 IOPL<3：IF、IOPL、VM、VIF、VIP 与保留位保持原值，RF 总是清零。
const POP_FLAGS: u64 = 0x0024_4dd5;
const RESUME_FLAG: u64 = 1 << 16;

impl Compiler {
    pub(in crate::backend) fn x64_push(
        &mut self,
        instruction: &Instruction,
        source: Operand,
        width: Width,
    ) -> Result<(), CompileError> {
        let bytes = self.x64_stack_bytes(instruction, width)?;
        if let Operand::Memory(address) = source {
            if self.is_soft_mmu(instruction.pc) {
                if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                    return Ok(());
                }
            } else if !self.x64_memory_address(instruction, address, bytes)? {
                return Ok(());
            }
            self.x64_stack_read(instruction, bytes);
        }
        let data = match source {
            Operand::Memory(_) => 23,
            Operand::Value(Value::Immediate(value)) => {
                self.read(Value::Immediate(value & width.mask()), 23)?
            }
            // PUSH RSP 存入递减之前的值。
            Operand::Value(Value::Register(Register::Gpr(4))) => {
                dynasm!(self.code; .arch aarch64; mov x23, x4);
                23
            }
            Operand::Value(value) => self.read(value, 23)?,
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
            Operand::Value(Value::Register(register @ Register::Gpr(index)))
                if index < if self.isa == Isa::X86 { 8 } else { 16 } =>
            {
                self.x64_pop_register(instruction, register, width, 4)
            }
            Operand::Memory(mut address) => {
                if self.is_soft_mmu(instruction.pc) {
                    self.x64_guest_stack_top();
                } else {
                    self.x64_stack_top();
                }
                self.x64_stack_read(instruction, bytes);
                // RSP/ESP 不能作为 SIB 索引；位移合并在 16/32 位截断与 FS/GS 叠加以前进行。
                if address.base == Value::Register(Register::Gpr(4)) {
                    address.displacement = address.displacement.wrapping_add(i64::from(bytes));
                }
                if self.is_soft_mmu(instruction.pc) {
                    if !self.x64_guest_address(instruction, address, u16::from(bytes))? {
                        return Ok(());
                    }
                    let rsp_displaced = self.layout(Layout {
                        bindings: vec![Binding {
                            register: Register::Gpr(4),
                            location: Location::Displaced {
                                hardware: 4,
                                delta: i64::from(bytes),
                            },
                        }],
                        ..Layout::default()
                    });
                    self.x64_soft_mmu_store_ea(
                        instruction,
                        width,
                        23,
                        0,
                        Pc::Guest(instruction.next_pc_for(self.isa)),
                        rsp_displaced,
                    );
                } else {
                    if !self.x64_memory_address(instruction, address, bytes)? {
                        return Ok(());
                    }
                    self.x64_stack_store(instruction, bytes, 23);
                    self.x64_stack_checkpoint(
                        instruction,
                        vec![Binding {
                            register: Register::Gpr(4),
                            location: Location::Displaced {
                                hardware: 4,
                                delta: i64::from(bytes),
                            },
                        }],
                    );
                }
                self.x64_add_sp(u32::from(bytes));
                self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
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
        self.checkpoint(Pc::Guest(instruction.pc), 0, false);
        self.constant(23, 2);
        self.emit_helper_call(crate::helpers::HelperId::X86Flags, 0);
        self.code.dynamic_label(materialized);
        self.known_flags = None;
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
        if self.is_soft_mmu(instruction.pc) {
            self.x64_guest_stack_top();
        } else {
            self.x64_stack_top();
        }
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
            orr x24, x24, 2
        );
        self.x64_add_sp(u32::from(bytes));
        let before = self.layout(Layout {
            bindings: vec![Binding {
                register: Register::Gpr(4),
                location: Location::Displaced {
                    hardware: 4,
                    delta: -i64::from(bytes),
                },
            }],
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
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), 0, false);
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
        let x86 = self.isa == Isa::X86;
        let full_width = if x86 { Width::Word } else { Width::Double };
        let next_pc = instruction.next_pc_for(self.isa);
        if self.is_soft_mmu(instruction.pc) {
            if x86 {
                dynasm!(self.code; .arch aarch64; mov w16, W(base));
            } else {
                dynasm!(self.code; .arch aarch64; mov x16, X(base));
            }
            self.x64_soft_mmu_load_ea(instruction, width, 23, 0, Pc::Guest(instruction.pc), 0);
        } else {
            let order = self.x64_load_order(instruction.pc);
            if let Register::Gpr(target @ (0..=3 | 5..=15)) = destination
                && (!x86 || target < 8)
                && base == 4
                && width == full_width
            {
                if matches!(order, X64LoadOrder::Lrcpc2 | X64LoadOrder::Lrcpc1) {
                    self.x64_stack_top();
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    self.emit_x64_load(instruction.pc, width, target, 16);
                } else {
                    self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                    // LDR Xt/Wt, [X27, X4]：直接写目的；RSP/ESP 随后一条 ADD 提交。
                    let load_op = if x86 { 0xb860_6800 } else { 0xf860_6800 };
                    self.code
                        .push_u32(load_op | (4 << 16) | (27 << 5) | u32::from(target));
                }
                self.x64_stack_checkpoint(
                    instruction,
                    vec![Binding {
                        register: Register::Gpr(4),
                        location: Location::Displaced {
                            hardware: 4,
                            delta: i64::from(bytes),
                        },
                    }],
                );
                if order == X64LoadOrder::HalfBarrier {
                    self.code.push_u32(DMB_ISHLD);
                }
                self.x64_add_sp(u32::from(bytes));
                self.checkpoint(Pc::Guest(next_pc), 0, false);
                return Ok(());
            }
            if matches!(order, X64LoadOrder::Lrcpc2 | X64LoadOrder::Lrcpc1) {
                if x86 {
                    // ADD X16, X27, W(base), UXTW
                    self.code.push_u32(0x8b20_4370 | (u32::from(base) << 16));
                } else {
                    dynasm!(self.code; .arch aarch64; add x16, x27, X(base));
                }
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                self.emit_x64_load(instruction.pc, width, 23, 16);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
            } else {
                self.checkpoint(Pc::Guest(instruction.pc), 0, true);
                // LDRH/LDR W/LDR X x23, [x27, Xbase]；x23 只是捕获值。
                let load_op = match bytes {
                    2 => 0x7860_6800,
                    4 => 0xb860_6800,
                    _ => 0xf860_6800,
                };
                self.code
                    .push_u32(load_op | (u32::from(base) << 16) | (27 << 5) | 23);
                self.checkpoint(Pc::Guest(instruction.pc), 0, false);
                if order == X64LoadOrder::HalfBarrier {
                    self.code.push_u32(DMB_ISHLD);
                }
            }
        }
        if destination == Register::Gpr(4) {
            if width == Width::Half {
                if x86 {
                    dynasm!(self.code; .arch aarch64;
                        add w16, WSP(base), u32::from(bytes);
                        bfi x16, x23, 0, 16;
                        mov w4, w16);
                } else {
                    // 高48位来自推进后的指针，包括低16位的进位。
                    dynasm!(self.code; .arch aarch64;
                        add x16, XSP(base), u32::from(bytes);
                        bfi x16, x23, 0, 16;
                        mov x4, x16);
                }
            } else if x86 {
                dynasm!(self.code; .arch aarch64; mov w4, w23);
            } else {
                dynasm!(self.code; .arch aarch64; mov x4, x23);
            }
            self.checkpoint(Pc::Guest(next_pc), 0, false);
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
        if x86 {
            dynasm!(self.code; .arch aarch64; add w4, WSP(base), u32::from(bytes));
        } else {
            dynasm!(self.code; .arch aarch64; add x4, XSP(base), u32::from(bytes));
        }
        self.x64_stack_checkpoint(
            instruction,
            vec![Binding {
                register: destination,
                location,
            }],
        );
        self.write(destination, 23, width)?;
        self.checkpoint(Pc::Guest(next_pc), 0, false);
        Ok(())
    }

    fn x64_stack_checkpoint(&mut self, instruction: &Instruction, bindings: Vec<Binding>) {
        let layout = self.layout(Layout {
            bindings,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc_for(self.isa)), layout, false);
    }

    pub(in crate::backend::control::x64) fn x64_stack_bytes(
        &self,
        instruction: &Instruction,
        width: Width,
    ) -> Result<u8, CompileError> {
        let valid = match self.isa {
            Isa::X64 => matches!(width, Width::Half | Width::Double),
            Isa::X86 => matches!(width, Width::Half | Width::Word),
            Isa::A64 => false,
        };
        if !valid {
            return Err(CompileError::X64Stack {
                isa: self.isa,
                pc: instruction.pc,
                width,
            });
        }
        Ok(width.bits() / 8)
    }
}
