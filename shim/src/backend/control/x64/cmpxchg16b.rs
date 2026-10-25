//! CMPXCHG16B：RDX:RAX 比较对齐 m128，RCX:RBX 提供新值，只替换 ZF。
use super::*;
use crate::backend::control::range::ConditionalBranch;
use crate::recovery::{X64AtomicKind, X64AtomicOutcome};

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_cmpxchg16b(
        &mut self,
        instruction: &Instruction,
        address: Address,
        locked: bool,
    ) -> Result<(), CompileError> {
        let preserve = self.layout(Layout {
            preserve_deferred: true,
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        if !self.x64_memory_address(instruction, address, 16)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        let unaligned = self.x64_fault_label(instruction, ExitKind::X64GeneralProtection);
        dynasm!(self.code; .arch aarch64; and x17, x23, 15);
        self.zero_condition(17, true, true, unaligned);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(locked);
        if self.native_lse {
            self.x64_cmpxchg16b_casp(instruction, preserve)?;
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg16b {
                    old_low: 24,
                    old_high: 25,
                },
                X64AtomicOutcome::Always,
                Width::Double,
            );
            self.x64_atomic_fence(locked);
            self.x64_atomic_reader_exit();
            self.x64_cmpxchg16b_finish(instruction, X64AtomicOutcome::Always)?;
        } else {
            let attempt = self.code.new_dynamic_label();
            let stored = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_cmpxchg16b_ldaxp();
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64;
                cmp x0, x24;
                ccmp x2, x25, 0, eq;
                csel x16, x3, x24, eq;
                csel x17, x1, x25, eq
            );
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_cmpxchg16b_stlxp(26, 16, 17);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg16b {
                    old_low: 24,
                    old_high: 25,
                },
                X64AtomicOutcome::Store { status: 26 },
                Width::Double,
            );
            self.x64_atomic_fence(locked);
            self.zero_condition(26, false, false, stored);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>stored);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg16b {
                    old_low: 24,
                    old_high: 25,
                },
                X64AtomicOutcome::Store { status: 26 },
                Width::Double,
            );
            self.x64_atomic_reader_exit();
            self.x64_cmpxchg16b_finish(instruction, X64AtomicOutcome::Store { status: 26 })?;
        }
        Ok(())
    }

    fn x64_cmpxchg16b_casp(
        &mut self,
        instruction: &Instruction,
        preserve: u32,
    ) -> Result<(), CompileError> {
        let expected_low = self.read(Value::Register(Register::Gpr(0)), 24)?;
        if expected_low != 24 {
            dynasm!(self.code; .arch aarch64; mov x24, X(expected_low));
        }
        let expected_high = self.read(Value::Register(Register::Gpr(2)), 25)?;
        if expected_high != 25 {
            dynasm!(self.code; .arch aarch64; mov x25, X(expected_high));
        }
        let desired_low = self.read(Value::Register(Register::Gpr(3)), 16)?;
        if desired_low != 16 {
            dynasm!(self.code; .arch aarch64; mov x16, X(desired_low));
        }
        let desired_high = self.read(Value::Register(Register::Gpr(1)), 17)?;
        if desired_high != 17 {
            dynasm!(self.code; .arch aarch64; mov x17, X(desired_high));
        }
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        // CASPAL 只编码偶数首寄存器：24/25 为期望值，16/17 为新值。
        self.code
            .push_u32(0x4820_7c00 | (1 << 22) | (1 << 15) | (24 << 16) | (23 << 5) | 16);
        Ok(())
    }

    fn x64_cmpxchg16b_ldaxp(&mut self) {
        self.code
            .push_u32(0xc87f_8000 | (25 << 10) | (23 << 5) | 24);
    }

    fn x64_cmpxchg16b_stlxp(&mut self, status: u8, low: u8, high: u8) {
        self.code.push_u32(
            0xc820_8000
                | (u32::from(status) << 16)
                | (u32::from(high) << 10)
                | (23 << 5)
                | u32::from(low),
        );
    }

    fn x64_cmpxchg16b_finish(
        &mut self,
        instruction: &Instruction,
        outcome: X64AtomicOutcome,
    ) -> Result<(), CompileError> {
        let failure = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg16b {
                old_low: 24,
                old_high: 25,
            },
            outcome,
            Width::Double,
        );
        dynasm!(self.code; .arch aarch64; cmp x0, x24; ccmp x2, x25, 0, eq);
        self.conditional_branch(ConditionalBranch::Flags(1), failure);
        self.x64_cmpxchg16b_flags();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failure);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg16b {
                old_low: 24,
                old_high: 25,
            },
            outcome,
            Width::Double,
        );
        self.x64_cmpxchg16b_flags();
        let bindings = [
            Binding {
                register: Register::Gpr(0),
                location: Location::Hardware(24),
            },
            Binding {
                register: Register::Gpr(2),
                location: Location::Hardware(25),
            },
        ];
        self.memory_checkpoint(instruction, &bindings);
        self.write(Register::Gpr(0), 24, Width::Double)?;
        self.write(Register::Gpr(2), 25, Width::Double)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_cmpxchg16b_flags(&mut self) {
        dynasm!(self.code; .arch aarch64;
            cmp x0, x24;
            ccmp x2, x25, 0, eq;
            cset x16, eq;
            bfi x22, xzr, 15, 1;
            lsl x16, x16, 15;
            orr x22, x22, x16
        );
        self.constant(16, 0x4000);
        dynasm!(self.code; .arch aarch64; orr x22, x22, x16);
        self.known_flags = None;
    }
}
