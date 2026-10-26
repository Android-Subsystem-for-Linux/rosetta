//! XADD 的寄存器交换加法与内存提交。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_xadd(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Register,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        match destination {
            Operand::Value(Value::Register(destination)) => {
                let preserve = self.layout(Layout {
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let old = self.read(Value::Register(destination), 25)?;
                if old != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(old));
                }
                let source_value = self.read(Value::Register(source), 24)?;
                if source_value != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
                }
                self.x64_atomic_add_value(width);
                let (destination_index, destination_shift) = Self::x64_register_parts(destination)?;
                let (source_index, source_shift) = Self::x64_register_parts(source)?;
                let bindings = if destination_index == source_index {
                    let original = self.read(Value::Register(Register::Gpr(source_index)), 23)?;
                    if original != 23 {
                        dynasm!(self.code; .arch aarch64; mov x23, X(original));
                    }
                    self.x64_atomic_insert(23, 25, width, source_shift);
                    self.x64_atomic_insert(23, 21, width, destination_shift);
                    vec![Binding {
                        register: Register::Gpr(source_index),
                        location: Location::Hardware(23),
                    }]
                } else {
                    vec![
                        Self::x64_result_binding(source, 25, width)?,
                        Self::x64_result_binding(destination, 21, width)?,
                    ]
                };
                // 纯整数操作可以在任一写回前完成；绑定覆盖所有部分写入状态。
                self.memory_checkpoint(instruction, &bindings);
                self.write(source, 25, width)?;
                self.write(destination, 21, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                Ok(())
            }
            Operand::Memory(address) => {
                self.x64_xadd_memory(instruction, address, source, width, locked)
            }
            _ => Err(CompileError::Register),
        }
    }

    fn x64_xadd_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        source: Register,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let source_value = self.read(Value::Register(source), 24)?;
        if source_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(locked);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        self.x64_xadd_aligned(instruction, source, width, locked, preserve)?;
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_xadd_unaligned(instruction, source, width, locked, preserve)?;
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_xadd_aligned(
        &mut self,
        instruction: &Instruction,
        source: Register,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            dynasm!(self.code; .arch aarch64; mov x17, x25);
            let attempt = self.code.new_dynamic_label();
            let retry = self.code.new_dynamic_label();
            let done = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.x64_atomic_add_value(width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_cas(width, 25, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xadd { source, old: 25 },
                X64AtomicOutcome::Compare {
                    actual: 25,
                    expected: 17,
                },
                width,
            );
            self.x64_atomic_fence(locked);
            dynasm!(self.code; .arch aarch64; cmp x25, x17);
            self.conditional_branch(ConditionalBranch::Flags(1), retry);
            self.x64_atomic_reader_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            dynasm!(self.code; .arch aarch64; b =>done; =>retry);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; mov x17, x25; b =>attempt);
            self.code.dynamic_label(done);
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.x64_atomic_add_value(width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xadd { source, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(locked);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xadd { source, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        Ok(())
    }

    fn x64_xadd_unaligned(
        &mut self,
        instruction: &Instruction,
        source: Register,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        let fallback = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_wide_rmw(instruction, width, locked, fallback)?;
        dynasm!(self.code; .arch aarch64; b =>done; =>fallback);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_reader_exit();
        self.x64_atomic_writer_enter(instruction, preserve);
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, width.bits() / 8, true);
        self.x64_atomic_read(instruction, width, preserve, 25)?;
        self.x64_atomic_add_value(width);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_atomic_store(width, 26, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Xadd { source, old: 25 },
            X64AtomicOutcome::Always,
            width,
        );
        self.x64_atomic_fence(locked);
        self.x64_atomic_writer_exit();
        self.write(source, 25, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        Ok(())
    }

    fn x64_atomic_add_value(&mut self, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, x25; mov x20, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64;
                and x19, x19, mask;
                and x20, x20, mask;
                and x25, x25, mask
            );
        }
        dynasm!(self.code; .arch aarch64; add x21, x19, x20; add x26, x25, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
        }
        self.constant(22, Binary::Add.flag_tag(width));
        self.known_flags = None;
    }
}
