//! CMPXCHG8B：EDX:EAX 比较 m64，RCX:RBX 提供新值，只替换 ZF。
use super::*;
use crate::backend::control::range::ConditionalBranch;
use crate::recovery::{X64AtomicKind, X64AtomicOutcome};

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(in crate::backend) fn x64_cmpxchg8b(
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
        self.x64_cmpxchg8b_pair(Register::Gpr(0), Register::Gpr(2), 26)?;
        self.x64_cmpxchg8b_pair(Register::Gpr(3), Register::Gpr(1), 24)?;
        if !self.x64_memory_address(instruction, address, 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);
        self.x64_atomic_reader_enter(instruction, preserve);
        self.x64_atomic_fence(locked);
        let unaligned = self.code.new_dynamic_label();
        let finish = self.code.new_dynamic_label();
        dynasm!(self.code; .arch aarch64; and x17, x23, 7);
        self.zero_condition(17, true, true, unaligned);
        self.x64_cmpxchg8b_aligned(instruction, locked, preserve)?;
        dynasm!(self.code; .arch aarch64; b =>finish; =>unaligned);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        let fallback = self.code.new_dynamic_label();
        self.x64_wide_rmw(instruction, Width::Double, locked, fallback)?;
        dynasm!(self.code; .arch aarch64; b =>finish; =>fallback);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_atomic_reader_exit();
        self.x64_atomic_writer_enter(instruction, preserve);
        dynasm!(self.code; .arch aarch64; mov x16, x23);
        self.x64_write_probe(instruction, 8, true);
        self.x64_atomic_read(instruction, Width::Double, preserve, 25)?;
        dynasm!(self.code; .arch aarch64; cmp x26, x25; csel x24, x24, x25, eq);
        self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
        self.x64_atomic_store(Width::Double, 24, 23);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg8b { old: 25 },
            X64AtomicOutcome::Always,
            Width::Double,
        );
        self.x64_atomic_fence(locked);
        self.x64_atomic_writer_exit();
        self.x64_cmpxchg8b_finish(instruction, X64AtomicOutcome::Always)?;
        self.code.dynamic_label(finish);
        Ok(())
    }

    fn x64_cmpxchg8b_aligned(
        &mut self,
        instruction: &Instruction,
        locked: bool,
        preserve: u32,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; mov x25, x26);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_cas(Width::Double, 26, 24, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg8b { old: 26 },
                X64AtomicOutcome::Always,
                Width::Double,
            );
            self.x64_atomic_fence(locked);
            self.x64_atomic_reader_exit();
            dynasm!(self.code; .arch aarch64; mov x17, x26);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg8b { old: 17 },
                X64AtomicOutcome::Always,
                Width::Double,
            );
            dynasm!(self.code; .arch aarch64; mov x26, x25; mov x25, x17);
            self.x64_cmpxchg8b_finish(instruction, X64AtomicOutcome::Always)?;
        } else {
            let attempt = self.code.new_dynamic_label();
            let stored = self.code.new_dynamic_label();
            self.code.dynamic_label(attempt);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            self.x64_exclusive_read(instruction, Width::Double, preserve, 25)?;
            dynasm!(self.code; .arch aarch64; cmp x26, x25; csel x16, x24, x25, eq);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, true);
            self.x64_exclusive_store(Width::Double, 17, 16, 23);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg8b { old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                Width::Double,
            );
            self.x64_atomic_fence(locked);
            self.zero_condition(17, false, false, stored);
            self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
            dynasm!(self.code; .arch aarch64; b =>attempt; =>stored);
            self.x64_atomic_completion(
                instruction,
                X64AtomicKind::Cmpxchg8b { old: 25 },
                X64AtomicOutcome::Store { status: 17 },
                Width::Double,
            );
            self.x64_atomic_reader_exit();
            self.x64_cmpxchg8b_finish(instruction, X64AtomicOutcome::Store { status: 17 })?;
        }
        Ok(())
    }

    fn x64_cmpxchg8b_pair(
        &mut self,
        low: Register,
        high: Register,
        destination: u8,
    ) -> Result<(), CompileError> {
        let low = self.read(Value::Register(low), destination)?;
        if low != destination {
            dynasm!(self.code; .arch aarch64; mov W(destination), W(low));
        } else {
            dynasm!(self.code; .arch aarch64; mov W(destination), W(destination));
        }
        let high = self.read(Value::Register(high), 17)?;
        dynasm!(self.code; .arch aarch64; bfi X(destination), X(high), 32, 32);
        Ok(())
    }

    fn x64_cmpxchg8b_finish(
        &mut self,
        instruction: &Instruction,
        outcome: X64AtomicOutcome,
    ) -> Result<(), CompileError> {
        let failure = self.code.new_dynamic_label();
        let done = self.code.new_dynamic_label();
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg8b { old: 25 },
            outcome,
            Width::Double,
        );
        dynasm!(self.code; .arch aarch64; cmp x26, x25);
        self.conditional_branch(ConditionalBranch::Flags(1), failure);
        self.x64_cmpxchg8b_flags();
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        dynasm!(self.code; .arch aarch64; b =>done; =>failure);
        self.x64_atomic_completion(
            instruction,
            X64AtomicKind::Cmpxchg8b { old: 25 },
            outcome,
            Width::Double,
        );
        self.x64_cmpxchg8b_flags();
        dynasm!(self.code; .arch aarch64; mov w24, w25; lsr x26, x25, 32);
        let bindings = [
            Binding {
                register: Register::Gpr(0),
                location: Location::Hardware(24),
            },
            Binding {
                register: Register::Gpr(2),
                location: Location::Hardware(26),
            },
        ];
        self.memory_checkpoint(instruction, &bindings);
        self.write(Register::Gpr(0), 24, Width::Double)?;
        self.write(Register::Gpr(2), 26, Width::Double)?;
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        self.code.dynamic_label(done);
        self.checkpoint(Pc::Guest(instruction.next_pc()), 0, false);
        Ok(())
    }

    fn x64_cmpxchg8b_flags(&mut self) {
        dynasm!(self.code; .arch aarch64;
            cmp x26, x25;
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
