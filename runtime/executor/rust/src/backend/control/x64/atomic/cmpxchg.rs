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
        let preserve = self.preserve_deferred_layout();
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
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let expected = self.read(Value::Register(Register::Gpr(0)), 26)?;
        if expected != 26 {
            dynasm!(self.code; .arch aarch64; mov x26, X(expected));
        }
        let source_value = self.read(Value::Register(source), 24)?;
        if source_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(source_value));
        }
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, u16::from(width.bits() / 8))? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);

        let op = AtomicOp {
            instruction,
            width,
            locked,
            preserve,
        };
        let kind = X64AtomicKind::Cmpxchg { old: 25 };
        self.x64_atomic_dispatch(
            op,
            |this| {
                if this.native_lse {
                    this.x64_cmpxchg_lse(op)
                } else {
                    // 比较失败也要写回旧值；保留 x24，独占重试后比较可能变为成功。
                    this.x64_atomic_llsc_loop(
                        op,
                        kind,
                        16,
                        |_| {},
                        |this| {
                            this.x64_atomic_sub_pair(26, 25, width);
                            dynasm!(this.code; .arch aarch64;
                                cmp x19, x20;
                                csel x16, x24, x25, eq
                            );
                        },
                    );
                    this.x64_cmpxchg_finish(
                        instruction,
                        width,
                        X64AtomicOutcome::Store { status: 17 },
                    )
                }
            },
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    kind,
                    24,
                    cross_4k,
                    |this| {
                        this.x64_atomic_sub_pair(26, 25, width);
                        dynasm!(this.code; .arch aarch64;
                            cmp x19, x20;
                            csel x24, x24, x25, eq
                        );
                    },
                    |this| this.x64_cmpxchg_finish(instruction, width, X64AtomicOutcome::Always),
                )
            },
        )
    }

    fn x64_cmpxchg_lse(&mut self, op: AtomicOp<'_>) -> Result<(), CompileError> {
        let AtomicOp {
            instruction,
            width,
            locked,
            preserve,
        } = op;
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

    fn x64_cmpxchg_finish(
        &mut self,
        instruction: &Instruction,
        width: Width,
        outcome: X64AtomicOutcome,
    ) -> Result<(), CompileError> {
        let failure = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; cmp x19, x20);
        self.conditional_branch(ConditionalBranch::Flags(1), failure);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failure);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg { old: 25 },
            outcome,
            width,
        );
        self.write(Register::Gpr(0), 25, width)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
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
        self.deferred_tag(Binary::Sub.flag_tag(width));
        self.known_flags = None;
    }
}
