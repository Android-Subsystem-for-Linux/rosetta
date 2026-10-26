//! CMPXCHG 的期望值、比较结果与内存提交。
use super::*;

impl Compiler {
    pub(in crate::backend) fn x64_cmpxchg(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Register,
        width: Width,
        locked: bool,
    ) -> Result<(), CompileError> {
        match destination {
            Operand::Value(Value::Register(destination)) => {
                self.x64_cmpxchg_register(instruction, destination, source, width)
            }
            Operand::Memory(address) => {
                self.x64_cmpxchg_memory(instruction, address, source, width, locked)
            }
            _ => Err(CompileError::Register),
        }
    }

    fn x64_cmpxchg_register(
        &mut self,
        instruction: &Instruction,
        destination: Register,
        source: Register,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let expected = self.read(Value::Register(Register::Gpr(0)), 26)?;
        if expected != 26 {
            dynasm!(self.code; .arch aarch64; mov x26, X(expected));
        }
        let old = self.read(Value::Register(destination), 25)?;
        if old != 25 {
            dynasm!(self.code; .arch aarch64; mov x25, X(old));
        }
        let source_value = self.read(Value::Register(source), 24)?;
        if source_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
        }
        self.x64_atomic_sub_pair(26, 25, width);
        let (destination_index, destination_shift) = Self::x64_register_parts(destination)?;
        // 成功目的按源值和位宽写回；失败目的完整保留，32 位也不能清高。
        let original = self.read(Value::Register(Register::Gpr(destination_index)), 23)?;
        if original != 23 {
            dynasm!(self.code; .arch aarch64; mov x23, X(original));
        }
        self.x64_atomic_insert(23, 24, width, destination_shift);
        // 失败时把实际旧值合并进原 RAX；成功则完整保留原 RAX。
        dynasm!(self.code; .arch aarch64; mov x17, x26);
        self.x64_atomic_insert(17, 25, width, 0);
        let original = self.read(Value::Register(Register::Gpr(destination_index)), 24)?;
        if original != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(original));
        }
        dynasm!(self.code; .arch aarch64; cmp x19, x20);
        let bindings = if destination_index == 0 {
            // 同一 RAX：成功采用目的结果；失败采用更新后的 accumulator，
            // 其中未写的目的高位已经与原始值一致。
            dynasm!(self.code; .arch aarch64; csel x24, x23, x17, eq);
            vec![Binding {
                register: Register::Gpr(0),
                location: Location::Hardware(24),
            }]
        } else {
            dynasm!(self.code; .arch aarch64;
                csel x24, x23, x24, eq;
                csel x25, x26, x17, eq
            );
            vec![
                Binding {
                    register: Register::Gpr(0),
                    location: Location::Hardware(25),
                },
                Binding {
                    register: Register::Gpr(destination_index),
                    location: Location::Hardware(24),
                },
            ]
        };
        self.memory_checkpoint(instruction, &bindings);
        if destination_index == 0 {
            self.write(Register::Gpr(0), 24, Width::Double)?;
        } else {
            self.write(Register::Gpr(0), 25, Width::Double)?;
            self.write(Register::Gpr(destination_index), 24, Width::Double)?;
        }
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_cmpxchg_memory(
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
        let expected = self.read(Value::Register(Register::Gpr(0)), 26)?;
        if expected != 26 {
            dynasm!(self.code; .arch aarch64; mov x26, X(expected));
        }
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
        if self.native_lse {
            self.x64_cmpxchg_lse(instruction, width, locked, preserve)?;
        } else {
            self.x64_cmpxchg_exclusive(instruction, width, locked, preserve)?;
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_cmpxchg_unaligned(instruction, width, locked, preserve)?;
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_cmpxchg_lse(
        &mut self,
        instruction: &Instruction,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        dynasm!(self.code; .arch aarch64; mov x17, x26);
        self.x64_atomic_sub_pair(26, 26, width);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_cas(width, 26, 24, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 26 },
            X64AtomicOutcome::Always,
            width,
        );
        self.x64_atomic_fence(locked);
        self.x64_atomic_reader_exit();
        let failure = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        // x19 是掩码后的原期望值；CAS 写回的是同位宽零扩展实际旧值。
        dynasm!(self.code; .arch aarch64; cmp x19, x26);
        self.conditional_branch(ConditionalBranch::Flags(1), failure);
        // 成功不写 RAX，尤其不能用 32 位写清除其高 32 位。
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failure);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 26 },
            X64AtomicOutcome::Always,
            width,
        );
        self.x64_atomic_sub_pair(17, 26, width);
        self.write(Register::Gpr(0), 26, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);

        Ok(())
    }

    fn x64_cmpxchg_exclusive(
        &mut self,
        instruction: &Instruction,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        let attempt = self.code.new_dynamic_label();
        let failure = self.code.new_dynamic_label();
        let success = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.code.dynamic_label(attempt);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_exclusive_read(instruction, width, preserve, 25)?;
        self.x64_atomic_sub_pair(26, 25, width);
        dynasm!(self.code; .arch aarch64;
            cmp x19, x20;
            csel x16, x24, x25, eq
        );
        // 比较失败也要写回旧值；保留 x24，独占重试后比较可能变为成功。
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_exclusive_store(width, 17, 16, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 25 },
            X64AtomicOutcome::Store { status: 17 },
            width,
        );
        self.x64_atomic_fence(locked);
        self.zero_condition(17, false, false, success);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 25 },
            X64AtomicOutcome::Store { status: 17 },
            width,
        );
        self.x64_atomic_reader_exit();
        dynasm!(self.code; .arch aarch64; cmp x19, x20);
        self.conditional_branch(ConditionalBranch::Flags(1), failure);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failure);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 25 },
            X64AtomicOutcome::Store { status: 17 },
            width,
        );
        self.write(Register::Gpr(0), 25, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);

        Ok(())
    }

    fn x64_cmpxchg_unaligned(
        &mut self,
        instruction: &Instruction,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        let fallback = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        self.x64_wide_rmw(instruction, width, locked, fallback)?;
        dynasm!(self.code; .arch aarch64; b =>finish; =>fallback);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_reader_exit();
        self.x64_atomic_writer_enter(instruction, preserve);
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, width.bits() / 8, true);
        self.x64_atomic_read(instruction, width, preserve, 25)?;
        self.x64_atomic_sub_pair(26, 25, width);
        dynasm!(self.code; .arch aarch64;
            cmp x19, x20;
            csel x24, x24, x25, eq
        );
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_atomic_store(width, 24, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 25 },
            X64AtomicOutcome::Always,
            width,
        );
        self.x64_atomic_fence(locked);
        self.x64_atomic_writer_exit();
        let failure = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cmp x19, x20);
        self.conditional_branch(ConditionalBranch::Flags(1), failure);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failure);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 25 },
            X64AtomicOutcome::Always,
            width,
        );
        self.write(Register::Gpr(0), 25, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(finish);
        Ok(())
    }

    pub(super) fn x64_atomic_sub_pair(&mut self, expected: u8, actual: u8, width: Width) {
        if expected != 19 {
            dynasm!(self.code; .arch aarch64; mov x19, X(expected));
        }
        if actual != 20 {
            dynasm!(self.code; .arch aarch64; mov x20, X(actual));
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x20, x20, mask);
        }
        dynasm!(self.code; .arch aarch64; sub x21, x19, x20);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask);
        }
        self.constant(22, Binary::Sub.flag_tag(width));
        self.known_flags = None;
    }
}
