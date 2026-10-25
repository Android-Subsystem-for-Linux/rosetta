//! x64 XADD/CMPXCHG：寄存器形式与可恢复的 LSE/LDXR 原子提交。
use super::*;
use crate::backend::control::range::ConditionalBranch;
use crate::recovery::{X64AtomicCompletion, X64AtomicKind, X64AtomicOutcome};
use crate::state::{AtomicSync, NativeControl};

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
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
                let (destination_index, destination_shift) =
                    Self::x64_atomic_register_parts(destination)?;
                let (source_index, source_shift) = Self::x64_atomic_register_parts(source)?;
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
                        self.x64_atomic_binding(source, 25, width)?,
                        self.x64_atomic_binding(destination, 21, width)?,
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
                let (destination_index, destination_shift) =
                    Self::x64_atomic_register_parts(destination)?;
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
            Operand::Memory(address) => {
                self.x64_cmpxchg_memory(instruction, address, source, width, locked)
            }
            _ => Err(CompileError::Register),
        }
    }

    pub(in crate::backend) fn x64_xchg(
        &mut self,
        instruction: &Instruction,
        destination: Operand,
        source: Register,
        width: Width,
    ) -> Result<(), CompileError> {
        match destination {
            Operand::Value(Value::Register(destination)) => {
                let preserve = self.layout(Layout {
                    preserve_deferred: true,
                    ..Layout::default()
                });
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                let old_destination = self.read(Value::Register(destination), 25)?;
                if old_destination != 25 {
                    dynasm!(self.code; .arch aarch64; mov x25, X(old_destination));
                }
                let old_source = self.read(Value::Register(source), 24)?;
                if old_source != 24 {
                    dynasm!(self.code; .arch aarch64; mov x24, X(old_source));
                }
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x25, x25, mask; and x24, x24, mask);
                }
                let (destination_index, destination_shift) =
                    Self::x64_atomic_register_parts(destination)?;
                let (source_index, source_shift) = Self::x64_atomic_register_parts(source)?;
                let bindings = if destination_index == source_index {
                    let original = self.read(Value::Register(Register::Gpr(source_index)), 23)?;
                    if original != 23 {
                        dynasm!(self.code; .arch aarch64; mov x23, X(original));
                    }
                    self.x64_atomic_insert(23, 25, width, source_shift);
                    self.x64_atomic_insert(23, 24, width, destination_shift);
                    vec![Binding {
                        register: Register::Gpr(source_index),
                        location: Location::Hardware(23),
                    }]
                } else {
                    vec![
                        self.x64_atomic_binding(source, 25, width)?,
                        self.x64_atomic_binding(destination, 24, width)?,
                    ]
                };
                self.memory_checkpoint(instruction, &bindings);
                self.write(source, 25, width)?;
                self.write(destination, 24, width)?;
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                Ok(())
            }
            Operand::Memory(address) => self.x64_xchg_memory(instruction, address, source, width),
            _ => Err(CompileError::Register),
        }
    }

    fn x64_xchg_memory(
        &mut self,
        instruction: &Instruction,
        address: Address,
        source: Register,
        width: Width,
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
        self.x64_atomic_fence(true);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        if self.native_lse {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_swp(width, 24, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_reader_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 24, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(true);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_atomic_reader_exit();
            self.x64_atomic_writer_enter(instruction, preserve);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 24, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Xchg { source, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_writer_exit();
            self.write(source, 25, width)?;
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    pub(in crate::backend) fn x64_locked_unary(
        &mut self,
        instruction: &Instruction,
        kind: UnaryKind,
        address: Address,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
            self.x64_capture_carry()?;
            dynasm!(self.code; .arch aarch64; mov x22, x26);
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(true);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        if self.native_lse {
            if kind == UnaryKind::Neg {
                self.x64_atomic_read(instruction, width, preserve, 25)?;
                dynasm!(self.code; .arch aarch64; mov x17, x25);
                let attempt = self.code.new_dynamic_label();
                let retry = self.code.new_dynamic_label();
                let done = self.code.new_dynamic_label();
                self.code.dynamic_label(attempt);
                self.x64_locked_unary_value(kind, width, 16);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                self.x64_cas(width, 25, 26, 23);
                self.x64_atomic_completion(
                    instruction,
                    X64AtomicKind::Unary { kind, old: 25 },
                    X64AtomicOutcome::Compare {
                        actual: 25,
                        expected: 17,
                    },
                    width,
                );
                self.x64_atomic_fence(true);
                dynasm!(self.code; .arch aarch64; cmp x25, x17);
                self.conditional_branch(ConditionalBranch::Flags(1), retry);
                self.x64_atomic_reader_exit();
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
                dynasm!(self.code; .arch aarch64; b =>done; =>retry);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
                dynasm!(self.code; .arch aarch64; mov x17, x25; b =>attempt);
                self.code.dynamic_label(done);
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            } else {
                if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
                    dynasm!(self.code; .arch aarch64; mov x16, x22);
                }
                self.x64_locked_unary_lse_operand(kind, width);
                self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
                let rmw = if kind == UnaryKind::Not {
                    Rmw::Xor
                } else {
                    Rmw::Add
                };
                self.x64_locked_rmw(rmw, width, 26, 25, 23);
                self.x64_atomic_completion(
                    instruction,
                    X64AtomicKind::Unary { kind, old: 25 },
                    X64AtomicOutcome::Always,
                    width,
                );
                self.x64_atomic_fence(true);
                self.x64_locked_unary_value(kind, width, 16);
                self.x64_atomic_reader_exit();
                self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            }
        } else {
            if matches!(kind, UnaryKind::Inc | UnaryKind::Dec) {
                dynasm!(self.code; .arch aarch64; mov x16, x22);
            }
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.x64_locked_unary_value(kind, width, 16);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Unary { kind, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(true);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Unary { kind, old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_atomic_reader_exit();
            self.x64_atomic_writer_enter(instruction, preserve);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            self.x64_locked_unary_value(kind, width, 22);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Unary { kind, old: 25 },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_writer_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_locked_unary_lse_operand(&mut self, kind: UnaryKind, width: Width) {
        let value = match kind {
            UnaryKind::Not | UnaryKind::Dec => width.mask(),
            UnaryKind::Inc => 1,
            UnaryKind::Neg => unreachable!("LOCK NEG uses CAS"),
        };
        self.constant(26, value);
    }

    fn x64_locked_unary_value(&mut self, kind: UnaryKind, width: Width, carry: u8) {
        match kind {
            UnaryKind::Not => {
                dynasm!(self.code; .arch aarch64; mvn x26, x25);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x26, x26, mask);
                }
            }
            UnaryKind::Neg => {
                dynasm!(self.code; .arch aarch64; mov x19, xzr; mov x20, x25);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x20, x20, mask);
                }
                dynasm!(self.code; .arch aarch64; neg x21, x20; mov x26, x21);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
                }
                self.constant(22, Binary::Sub.flag_tag(width));
            }
            UnaryKind::Inc | UnaryKind::Dec => {
                dynasm!(self.code; .arch aarch64; mov x19, x25);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x19, x19, mask);
                }
                self.constant(20, 1);
                let binary = if kind == UnaryKind::Inc {
                    Binary::Add
                } else {
                    Binary::Sub
                };
                match binary {
                    Binary::Add => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
                    Binary::Sub => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
                    _ => unreachable!("LOCK unary carry kind"),
                }
                dynasm!(self.code; .arch aarch64; mov x26, x21);
                if width != Width::Double {
                    let mask = width.mask();
                    dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
                }
                dynasm!(self.code; .arch aarch64; mov x17, X(carry));
                self.constant(22, binary.flag_tag(width) | 0x20);
                dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x22, x22, x17);
            }
        }
        self.known_flags = None;
    }

    pub(in crate::backend) fn x64_locked_binary(
        &mut self,
        instruction: &Instruction,
        kind: Binary,
        address: Address,
        right: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let right_value = self.read(right, 24)?;
        if right_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(right_value));
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(true);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        if self.native_lse {
            self.x64_locked_lse_operand(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            let rmw = match kind {
                Binary::And => Rmw::Clear,
                Binary::Or => Rmw::Set,
                Binary::Xor => Rmw::Xor,
                Binary::Add | Binary::Sub => Rmw::Add,
            };
            self.x64_locked_rmw(rmw, width, 26, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Binary {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_binary_value(kind, width);
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.x64_locked_binary_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Binary {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(true);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Binary {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_atomic_reader_exit();
            self.x64_atomic_writer_enter(instruction, preserve);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            self.x64_locked_binary_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Binary {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_writer_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_locked_lse_operand(&mut self, kind: Binary, width: Width) {
        match kind {
            Binary::And => dynasm!(self.code; .arch aarch64; mvn x26, x24),
            Binary::Sub => dynasm!(self.code; .arch aarch64; mov x26, x24; neg x26, x26),
            _ => dynasm!(self.code; .arch aarch64; mov x26, x24),
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x26, x26, mask);
        }
    }

    fn x64_locked_binary_value(&mut self, kind: Binary, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, x25; mov x20, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x20, x20, mask);
        }
        match kind {
            Binary::Add => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
            Binary::Sub => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
            Binary::And => dynasm!(self.code; .arch aarch64; and x21, x19, x20),
            Binary::Or => dynasm!(self.code; .arch aarch64; orr x21, x19, x20),
            Binary::Xor => dynasm!(self.code; .arch aarch64; eor x21, x19, x20),
        }
        dynasm!(self.code; .arch aarch64; mov x26, x21);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
        }
        self.constant(22, kind.flag_tag(width));
        self.known_flags = None;
    }

    pub(in crate::backend) fn x64_locked_carry(
        &mut self,
        instruction: &Instruction,
        kind: CarryBinaryKind,
        address: Address,
        right: Value,
        width: Width,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_capture_carry()?;
        dynasm!(self.code; .arch aarch64; mov x22, x26);
        let right_value = self.read(right, 24)?;
        if right_value != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(right_value));
        }
        if !self.x64_memory_address(instruction, address, width.bits() / 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(true);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        if width != Width::Byte {
            let mask = u64::from(width.bits() / 8 - 1);
            dynasm!(self.code; .arch aarch64; and x17, x23, mask);
            self.zero_condition(17, true, true, unaligned);
        }
        if self.native_lse {
            self.x64_locked_carry_lse_operand(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_locked_rmw(Rmw::Add, width, 26, 25, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_locked_carry_value(kind, width);
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        } else {
            let attempt = self.code.new_dynamic_label();
            let success = self.code.new_dynamic_label();
            // x16 在全部 STLXR 重试中保留旧 CF；x17 只保存本次 store status。
            dynasm!(self.code; .arch aarch64; mov x16, x22);
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; mov x22, x16);
            self.x64_exclusive_read(instruction, width, preserve, 25)?;
            self.x64_locked_carry_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_fence(true);
            self.zero_condition(17, false, false, success);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Store { status: 17 },
                width,
            );
            self.x64_atomic_reader_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_atomic_reader_exit();
            self.x64_atomic_writer_enter(instruction, preserve);
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_write_probe(instruction, width.bits() / 8, true);
            self.x64_atomic_read(instruction, width, preserve, 25)?;
            self.x64_locked_carry_value(kind, width);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_atomic_store(width, 26, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Carry {
                    kind,
                    right,
                    old: 25,
                },
                X64AtomicOutcome::Always,
                width,
            );
            self.x64_atomic_fence(true);
            self.x64_atomic_writer_exit();
            self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
            self.code.dynamic_label(finish);
        }
        Ok(())
    }

    fn x64_locked_carry_lse_operand(&mut self, kind: CarryBinaryKind, width: Width) {
        match kind {
            CarryBinaryKind::Add => {
                dynasm!(self.code; .arch aarch64; mov x26, x24; add x26, x26, x22)
            }
            CarryBinaryKind::Subtract => {
                dynasm!(self.code; .arch aarch64; mov x26, x24; neg x26, x26; sub x26, x26, x22)
            }
        }
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x26, x26, mask);
        }
    }

    fn x64_locked_carry_value(&mut self, kind: CarryBinaryKind, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, x25; mov x20, x24);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x19, x19, mask; and x20, x20, mask);
        }
        match kind {
            CarryBinaryKind::Add => {
                dynasm!(self.code; .arch aarch64; add x21, x19, x20; add x21, x21, x22)
            }
            CarryBinaryKind::Subtract => {
                dynasm!(self.code; .arch aarch64; sub x21, x19, x20; sub x21, x21, x22)
            }
        }
        dynasm!(self.code; .arch aarch64; mov x26, x21);
        if width != Width::Double {
            let mask = width.mask();
            dynasm!(self.code; .arch aarch64; and x21, x21, mask; and x26, x26, mask);
        }
        dynasm!(self.code; .arch aarch64; mov x17, x22);
        self.constant(22, kind.flag_tag(width));
        dynasm!(self.code; .arch aarch64; lsl x17, x17, 6; orr x22, x22, x17);
        self.known_flags = None;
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
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_xadd_unaligned(instruction, source, width, locked, preserve)?;
            self.code.dynamic_label(finish);
        }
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
        } else {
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
                csel x24, x24, x25, eq
            );
            // Intel 要求比较失败也产生目的写周期：此时原子写回实际旧值。
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(width, 17, 24, 23);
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
        }
        if width != Width::Byte {
            dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_cmpxchg_unaligned(instruction, width, locked, preserve)?;
            self.code.dynamic_label(finish);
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
        Ok(())
    }

    fn x64_cmpxchg_unaligned(
        &mut self,
        instruction: &Instruction,
        width: Width,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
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
        Ok(())
    }

    pub(super) fn x64_atomic_store(&mut self, width: Width, source: u8, base: u8) {
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; strb W(source), [X(base)]),
            Width::Half => dynasm!(self.code; .arch aarch64; strh W(source), [X(base)]),
            Width::Word => dynasm!(self.code; .arch aarch64; str W(source), [X(base)]),
            Width::Double => dynasm!(self.code; .arch aarch64; str X(source), [X(base)]),
        }
    }

    pub(super) fn x64_atomic_fence(&mut self, locked: bool) {
        if locked {
            dynasm!(self.code; .arch aarch64; dmb ish);
        }
    }

    pub(super) fn x64_atomic_reader_enter(&mut self, instruction: &Instruction, preserve: u32) {
        let retry = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.code.dynamic_label(retry);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; ldar w17, [x16]);
        self.zero_condition(17, false, true, retry);
        self.x64_atomic_sync_reader(16);
        dynasm!(self.code; .arch aarch64; mov w17, 1; stlr w17, [x16]);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; ldar w17, [x16]);
        self.zero_condition(17, false, false, done);
        self.x64_atomic_sync_reader(16);
        dynasm!(self.code; .arch aarch64; stlr wzr, [x16]; b =>retry);
        self.code.dynamic_label(done);
        self.known_flags = None;
    }

    pub(super) fn x64_atomic_reader_exit(&mut self) {
        self.x64_atomic_sync_reader(16);
        dynasm!(self.code; .arch aarch64; stlr wzr, [x16]);
    }

    pub(super) fn x64_atomic_writer_enter(&mut self, instruction: &Instruction, preserve: u32) {
        let attempt = self.code.new_dynamic_label();
        let scan = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.code.dynamic_label(attempt);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; ldaxr w17, [x16]);
        self.zero_condition(17, false, true, attempt);
        self.load64(25, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr x25, [x25, NativeControl::ATOMIC_OWNER];
            stlxr w17, w25, [x16]
        );
        self.zero_condition(17, false, true, attempt);
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64;
            ldr w25, [x16, AtomicSync::HIGH_WATER];
            add x16, x16, AtomicSync::READERS
        );
        self.zero_condition(25, false, false, done);
        self.code.dynamic_label(scan);
        dynasm!(self.code; .arch aarch64; ldar w17, [x16]);
        self.zero_condition(17, false, true, scan);
        dynasm!(self.code; .arch aarch64; add x16, x16, 4; subs w25, w25, 1);
        self.conditional_branch(ConditionalBranch::Flags(1), scan);
        self.code.dynamic_label(done);
        self.known_flags = None;
    }

    pub(super) fn x64_atomic_writer_exit(&mut self) {
        self.x64_atomic_sync_shared(16);
        dynasm!(self.code; .arch aarch64; stlr wzr, [x16]);
    }

    fn x64_atomic_sync_shared(&mut self, destination: u8) {
        self.load64(destination, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr X(destination), [X(destination), NativeControl::ATOMIC_SHARED]
        );
    }

    fn x64_atomic_sync_reader(&mut self, destination: u8) {
        self.load64(destination, Frame::CONTROL);
        dynasm!(self.code; .arch aarch64;
            ldr X(destination), [X(destination), NativeControl::ATOMIC_READER]
        );
    }

    pub(super) fn x64_atomic_completion(
        &mut self,
        instruction: &Instruction,
        kind: X64AtomicKind,
        outcome: X64AtomicOutcome,
        width: Width,
    ) {
        let layout = self.layout(Layout {
            complete_atomic: Some(X64AtomicCompletion {
                pc: instruction.pc,
                next_pc: instruction.next_pc(),
                kind,
                outcome,
                width,
            }),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
    }

    fn x64_atomic_register_parts(register: Register) -> Result<(u8, u32), CompileError> {
        match register {
            Register::Gpr(index) if index < 16 => Ok((index, 0)),
            Register::HighByte(index) if index < 4 => Ok((index, 8)),
            _ => Err(CompileError::Register),
        }
    }

    pub(super) fn x64_atomic_binding(
        &self,
        register: Register,
        hardware: u8,
        width: Width,
    ) -> Result<Binding, CompileError> {
        let (original, shift) = Self::x64_atomic_register_parts(register)?;
        let location = match (width, shift) {
            (Width::Byte | Width::Half, 0) | (Width::Byte, 8) => Location::Partial {
                hardware,
                original,
                shift: shift as u8,
                width,
            },
            (Width::Word | Width::Double, 0) => Location::Hardware(hardware),
            _ => return Err(CompileError::Register),
        };
        Ok(Binding {
            register: Register::Gpr(original),
            location,
        })
    }

    fn x64_atomic_insert(&mut self, destination: u8, source: u8, width: Width, shift: u32) {
        match (width, shift) {
            (Width::Byte | Width::Half, 0) | (Width::Byte, 8) => {
                dynasm!(self.code; .arch aarch64;
                    bfi X(destination), X(source), shift, u32::from(width.bits())
                );
            }
            (Width::Word, 0) => dynasm!(self.code; .arch aarch64; mov W(destination), W(source)),
            (Width::Double, 0) if destination != source => {
                dynasm!(self.code; .arch aarch64; mov X(destination), X(source));
            }
            (Width::Double, 0) => {}
            _ => unreachable!("validated x64 atomic register width and shift"),
        }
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

    fn x64_atomic_sub_pair(&mut self, expected: u8, actual: u8, width: Width) {
        dynasm!(self.code; .arch aarch64; mov x19, X(expected); mov x20, X(actual));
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

    pub(super) fn x64_atomic_read(
        &mut self,
        instruction: &Instruction,
        width: Width,
        preserve: u32,
        destination: u8,
    ) -> Result<(), CompileError> {
        dynasm!(self.code; .arch aarch64; dmb ish);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        match width {
            Width::Byte => dynasm!(self.code; .arch aarch64; ldrb W(destination), [x23]),
            Width::Half => dynasm!(self.code; .arch aarch64; ldrh W(destination), [x23]),
            Width::Word => dynasm!(self.code; .arch aarch64; ldr W(destination), [x23]),
            Width::Double => dynasm!(self.code; .arch aarch64; ldr X(destination), [x23]),
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; dmb ish);
        Ok(())
    }

    pub(super) fn x64_exclusive_read(
        &mut self,
        instruction: &Instruction,
        width: Width,
        preserve: u32,
        destination: u8,
    ) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        let size = width.bits().trailing_zeros() - 3;
        self.code
            .push_u32(0x085f_7c00 | (size << 30) | (1 << 15) | (23 << 5) | u32::from(destination));
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        Ok(())
    }

    pub(super) fn x64_locked_rmw(
        &mut self,
        kind: Rmw,
        width: Width,
        source: u8,
        destination: u8,
        base: u8,
    ) {
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x3820_0000
                | (size << 30)
                | (1 << 23)
                | (1 << 22)
                | ((kind as u32) << 12)
                | (u32::from(source) << 16)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }

    fn x64_swp(&mut self, width: Width, source: u8, destination: u8, base: u8) {
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x3820_0000
                | (size << 30)
                | (1 << 23)
                | (1 << 22)
                | ((Rmw::Swap as u32) << 12)
                | (u32::from(source) << 16)
                | (u32::from(base) << 5)
                | u32::from(destination),
        );
    }

    pub(super) fn x64_cas(&mut self, width: Width, expected: u8, desired: u8, base: u8) {
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x08a0_7c00
                | (size << 30)
                | (1 << 22)
                | (1 << 15)
                | (u32::from(expected) << 16)
                | (u32::from(base) << 5)
                | u32::from(desired),
        );
    }

    pub(super) fn x64_exclusive_store(&mut self, width: Width, status: u8, data: u8, base: u8) {
        let size = width.bits().trailing_zeros() - 3;
        self.code.push_u32(
            0x0800_7c00
                | (size << 30)
                | (1 << 15)
                | (u32::from(status) << 16)
                | (u32::from(base) << 5)
                | u32::from(data),
        );
    }
}
