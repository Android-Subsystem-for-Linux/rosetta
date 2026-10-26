//! 以同一对齐128位原子容器更新未对齐字段，邻接字节参与比较但保持原值。
use super::*;

impl Compiler {
    pub(in crate::backend::control::x64) fn x64_wide_rmw(
        &mut self,
        instruction: &Instruction,
        width: Width,
        locked: bool,
        fallback: DynamicLabel,
    ) -> Result<(), CompileError> {
        dynasm!(self.code; .arch aarch64; and x16, x23, 15;
            add x16, x16, u32::from(width.bits() / 8); cmp x16, 16);
        self.conditional_branch(ConditionalBranch::Flags(8), fallback);
        let kind = Self::x64_wide_effects(instruction)?;
        let previous = self.x64_wide_borrow();
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        // 原操作数上的同值字节写探针保留真实故障地址；容器不越出该页。
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        if self.native_lse {
            self.x64_cas(Width::Byte, 31, 31, 23);
        } else {
            dynasm!(self.code; .arch aarch64; mov x16, x23);
            self.x64_probe_byte(instruction, preserve);
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_wide_inputs(instruction, width);
        dynasm!(self.code; .arch aarch64; and x26, x23, 0xffff_ffff_ffff_fff0;
            and x24, x23, 7; lsl x24, x24, 3);
        let attempt = self.code.new_dynamic_label();
        let success = self.code.new_dynamic_label();
        if self.native_lse {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            dynasm!(self.code; .arch aarch64; ldp x0, x1, [x26]);
        }
        self.code.dynamic_label(attempt);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.native_lse {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.code.push_u32(0xc87f_8000 | (1 << 10) | (26 << 5)); // LDAXP X0,X1,[X26].
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        }
        self.x64_wide_value(instruction, width);
        let outcome = self.x64_wide_store(instruction, preserve);
        self.x64_atomic_completion(instruction, kind, outcome, width);
        self.x64_atomic_fence(locked);
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; cmp x0, x16; ccmp x1, x17, 0, eq);
            self.conditional_branch(ConditionalBranch::Flags(0), success);
        } else {
            self.zero_condition(17, false, false, success);
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        dynasm!(self.code; .arch aarch64; b =>attempt; =>success);
        self.x64_wide_finish(instruction, kind, width)?;
        (self.recovery_base, self.recovery_base_id) = previous;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.known_flags = None;
        Ok(())
    }

    fn x64_wide_effects(instruction: &Instruction) -> Result<X64AtomicKind, CompileError> {
        Ok(match instruction.operation {
            Operation::X64Xadd { source, .. } => X64AtomicKind::Xadd { source, old: 19 },
            Operation::X64LockedBinary { kind, right, .. } => X64AtomicKind::Binary {
                kind,
                right,
                old: 19,
            },
            Operation::X64LockedCarry { kind, right, .. } => X64AtomicKind::Carry {
                kind,
                right,
                old: 19,
            },
            Operation::X64LockedUnary { kind, .. } => X64AtomicKind::Unary {
                kind,
                old: if kind == UnaryKind::Neg { 20 } else { 19 },
            },
            Operation::X64Xchg { source, .. } => X64AtomicKind::Xchg { source, old: 19 },
            Operation::X64Cmpxchg { .. } => X64AtomicKind::Cmpxchg { old: 20 },
            Operation::X64Cmpxchg8b { .. } => X64AtomicKind::Cmpxchg8b { old: 20 },
            Operation::X64BitTest { kind, .. } if kind != BitTestKind::Test => {
                X64AtomicKind::BitTest {
                    old: 19,
                    offset: 20,
                }
            }
            _ => return Err(CompileError::Unsupported("wide atomic operation")),
        })
    }

    fn x64_wide_inputs(&mut self, instruction: &Instruction, width: Width) {
        let carry_tag = match instruction.operation {
            Operation::X64LockedCarry { kind, .. } => Some(kind.flag_tag(width)),
            Operation::X64LockedUnary {
                kind: UnaryKind::Inc,
                ..
            } => Some(Binary::Add.flag_tag(width) | 0x20),
            Operation::X64LockedUnary {
                kind: UnaryKind::Dec,
                ..
            } => Some(Binary::Sub.flag_tag(width) | 0x20),
            _ => None,
        };
        if let Some(tag) = carry_tag {
            dynasm!(self.code; .arch aarch64; lsl x17, x22, 6);
            self.constant(22, tag);
            dynasm!(self.code; .arch aarch64; orr x22, x22, x17);
        }
        match instruction.operation {
            Operation::X64Cmpxchg { .. } | Operation::X64Cmpxchg8b { .. } => {
                dynasm!(self.code; .arch aarch64; mov x19, x26; mov x25, x24);
                if width != Width::Double {
                    dynasm!(self.code; .arch aarch64; and x19, x19, width.mask());
                }
            }
            Operation::X64LockedUnary {
                kind: UnaryKind::Inc | UnaryKind::Dec,
                ..
            } => self.constant(20, 1),
            Operation::X64LockedUnary { .. } => {}
            _ => {
                dynasm!(self.code; .arch aarch64; mov x20, x24);
                if width != Width::Double {
                    dynasm!(self.code; .arch aarch64; and x20, x20, width.mask());
                }
            }
        }
    }

    fn x64_wide_finish(
        &mut self,
        instruction: &Instruction,
        mut kind: X64AtomicKind,
        width: Width,
    ) -> Result<(), CompileError> {
        self.x64_atomic_completion(instruction, kind, X64AtomicOutcome::Always, width);
        self.x64_atomic_reader_exit();
        kind = self.x64_wide_commit_flags(instruction, kind, width);
        dynasm!(self.code; .arch aarch64; ldp x0, x1, [x28, Frame::register_offset(0) as i32];
            ldp x2, x3, [x28, Frame::register_offset(2) as i32]);
        match kind {
            X64AtomicKind::Xadd { source, old } | X64AtomicKind::Xchg { source, old } => {
                self.write(source, old, width)?
            }
            X64AtomicKind::Cmpxchg { old } => {
                let unchanged = self.code.new_dynamic_label();
                dynasm!(self.code; .arch aarch64; cmp x19, x20);
                self.conditional_branch(ConditionalBranch::Flags(0), unchanged);
                self.write(Register::Gpr(0), old, width)?;
                self.code.dynamic_label(unchanged);
            }
            X64AtomicKind::Cmpxchg8b { old } => {
                let unchanged = self.code.new_dynamic_label();
                self.zero_condition(26, true, true, unchanged);
                self.write(Register::Gpr(0), old, Width::Word)?;
                dynasm!(self.code; .arch aarch64; lsr x17, x25, 32);
                self.write(Register::Gpr(2), 17, Width::Word)?;
                self.code.dynamic_label(unchanged);
            }
            _ => {}
        }
        Ok(())
    }

    fn x64_wide_commit_flags(
        &mut self,
        instruction: &Instruction,
        mut kind: X64AtomicKind,
        width: Width,
    ) -> X64AtomicKind {
        match kind {
            X64AtomicKind::Xchg { source, .. } => {
                dynasm!(self.code; .arch aarch64; mov x25, x19);
                kind = X64AtomicKind::Xchg { source, old: 25 };
            }
            X64AtomicKind::Unary {
                kind: UnaryKind::Not,
                ..
            } => {
                dynasm!(self.code; .arch aarch64; mov x25, x19);
                kind = X64AtomicKind::Unary {
                    kind: UnaryKind::Not,
                    old: 25,
                };
            }
            X64AtomicKind::BitTest { .. } => {
                dynasm!(self.code; .arch aarch64; mov x25, x19; mov x24, x20);
                kind = X64AtomicKind::BitTest {
                    old: 25,
                    offset: 24,
                };
            }
            X64AtomicKind::Cmpxchg8b { .. } => {
                dynasm!(self.code; .arch aarch64; mov x25, x20; mov x24, x19);
                kind = X64AtomicKind::Cmpxchg8b { old: 25 };
            }
            X64AtomicKind::Cmpxchg { .. } => {
                self.x64_atomic_sub_pair(19, 20, width);
                return kind;
            }
            _ => return kind,
        }
        self.x64_atomic_completion(instruction, kind, X64AtomicOutcome::Always, width);
        let offset = Frame::DEFERRED as i32;
        dynasm!(self.code; .arch aarch64; ldp x19, x20, [x28, offset]; ldp x21, x22, [x28, offset + 16]);
        match kind {
            X64AtomicKind::BitTest { .. } => {
                dynasm!(self.code; .arch aarch64; lsrv x17, x25, x24; and x17, x17, 1);
                self.x64_bit_test_patch();
            }
            X64AtomicKind::Cmpxchg8b { .. } => {
                dynasm!(self.code; .arch aarch64; cmp x24, x25; cset x26, eq;
                    bfi x22, xzr, 15, 1; lsl x16, x26, 15; orr x22, x22, x16);
                self.constant(16, 0x4000);
                dynasm!(self.code; .arch aarch64; orr x22, x22, x16);
            }
            _ => {}
        }
        kind
    }

    fn x64_wide_borrow(&mut self) -> (Layout, u32) {
        let previous = (self.recovery_base.clone(), self.recovery_base_id);
        dynasm!(self.code; .arch aarch64; stp x0, x1, [x28, Frame::register_offset(0) as i32];
            stp x2, x3, [x28, Frame::register_offset(2) as i32]);
        self.recovery_base
            .bindings
            .extend((0..4).map(|index| Binding {
                register: Register::Gpr(index),
                location: Location::Frame(Register::Gpr(index)),
            }));
        self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
        previous
    }

    fn x64_wide_value(&mut self, instruction: &Instruction, width: Width) {
        let old = if matches!(
            instruction.operation,
            Operation::X64Cmpxchg { .. } | Operation::X64Cmpxchg8b { .. }
        ) {
            20
        } else {
            19
        };
        let upper = self.code.new_dynamic_label();
        let value = self.code.new_dynamic_label();
        self.x64_bit_condition(23, 3, true, upper);
        dynasm!(self.code; .arch aarch64; lsrv X(old), x0, x24;
            neg x17, x24; lslv x17, x1, x17; orr X(old), X(old), x17; b =>value;
            =>upper; lsrv X(old), x1, x24; =>value);
        if width != Width::Double {
            dynasm!(self.code; .arch aarch64; and XSP(old), X(old), width.mask());
        }
        match instruction.operation {
            Operation::X64Xadd { .. } => self.x64_wide_binary_value(Binary::Add, width),
            Operation::X64LockedBinary { kind, .. } => self.x64_wide_binary_value(kind, width),
            Operation::X64LockedCarry { kind, .. } => {
                dynasm!(self.code; .arch aarch64; ubfx x17, x22, 6, 1);
                match kind {
                    CarryBinaryKind::Add => {
                        dynasm!(self.code; .arch aarch64; add x21, x19, x20; add x21, x21, x17)
                    }
                    CarryBinaryKind::Subtract => {
                        dynasm!(self.code; .arch aarch64; sub x21, x19, x20; sub x21, x21, x17)
                    }
                }
            }
            Operation::X64Cmpxchg { .. } | Operation::X64Cmpxchg8b { .. } => {
                dynasm!(self.code; .arch aarch64; cmp x19, x20; csel x21, x25, x20, eq);
            }
            Operation::X64BitTest { kind, .. } => {
                dynasm!(self.code; .arch aarch64; mov x17, 1; lslv x17, x17, x20);
                match kind {
                    BitTestKind::Set => dynasm!(self.code; .arch aarch64; orr x21, x19, x17),
                    BitTestKind::Reset => dynasm!(self.code; .arch aarch64; bic x21, x19, x17),
                    BitTestKind::Complement => dynasm!(self.code; .arch aarch64; eor x21, x19, x17),
                    BitTestKind::Test => unreachable!("read-only bit test"),
                }
            }
            Operation::X64LockedUnary { kind, .. } => self.x64_wide_unary_value(kind, width),
            Operation::X64Xchg { .. } => dynasm!(self.code; .arch aarch64; mov x21, x20),
            _ => unreachable!("validated wide operation"),
        }
        if width != Width::Double {
            dynasm!(self.code; .arch aarch64; and x21, x21, width.mask());
        }
        self.x64_wide_insert(width);
    }

    fn x64_wide_unary_value(&mut self, kind: UnaryKind, width: Width) {
        match kind {
            UnaryKind::Not => dynasm!(self.code; .arch aarch64; mvn x21, x19),
            UnaryKind::Neg => {
                dynasm!(self.code; .arch aarch64; mov x20, x19; mov x19, xzr; neg x21, x20);
                self.constant(22, Binary::Sub.flag_tag(width));
            }
            UnaryKind::Inc => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
            UnaryKind::Dec => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
        }
    }

    fn x64_wide_binary_value(&mut self, kind: Binary, width: Width) {
        match kind {
            Binary::Add => dynasm!(self.code; .arch aarch64; add x21, x19, x20),
            Binary::Sub => dynasm!(self.code; .arch aarch64; sub x21, x19, x20),
            Binary::And => dynasm!(self.code; .arch aarch64; and x21, x19, x20),
            Binary::Or => dynasm!(self.code; .arch aarch64; orr x21, x19, x20),
            Binary::Xor => dynasm!(self.code; .arch aarch64; eor x21, x19, x20),
        }
        self.constant(22, kind.flag_tag(width));
    }

    fn x64_wide_insert(&mut self, width: Width) {
        let upper = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.constant(16, width.mask());
        dynasm!(self.code; .arch aarch64; lslv x2, x16, x24; lslv x17, x21, x24);
        self.x64_bit_condition(23, 3, true, upper);
        dynasm!(self.code; .arch aarch64; bic x2, x0, x2; orr x2, x2, x17;
            neg x17, x24; lsrv x3, x16, x17; bic x3, x1, x3;
            lsrv x17, x21, x17; orr x3, x3, x17; b =>done;
            =>upper; bic x3, x1, x2; orr x3, x3, x17; mov x2, x0; =>done);
    }

    fn x64_wide_store(&mut self, instruction: &Instruction, preserve: u32) -> X64AtomicOutcome {
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; mov x16, x0; mov x17, x1);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.code
                .push_u32(0x4820_7c00 | (1 << 22) | (1 << 15) | (26 << 5) | 2);
            X64AtomicOutcome::ComparePair {
                actual_low: 0,
                actual_high: 1,
                expected_low: 16,
                expected_high: 17,
            }
        } else {
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.code
                .push_u32(0xc820_8000 | (17 << 16) | (3 << 10) | (26 << 5) | 2);
            X64AtomicOutcome::Store { status: 17 }
        }
    }
}
