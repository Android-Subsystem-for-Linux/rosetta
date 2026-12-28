//! CMPXCHG8B：EDX:EAX 比较 m64，RCX:RBX 提供新值，只替换 ZF。
use super::*;
use crate::backend::control::range::ConditionalBranch;
use crate::recovery::{X64AtomicKind, X64AtomicOutcome};

impl Compiler {
    pub(in crate::backend) fn x64_cmpxchg8b(
        &mut self,
        instruction: &Instruction,
        address: Address,
        locked: bool,
    ) -> Result<(), CompileError> {
        let preserve = self.preserve_deferred_layout();
        self.checkpoint(Pc::Guest(instruction.pc), preserve, false);
        self.x64_cmpxchg8b_pair(Register::Gpr(0), Register::Gpr(2), 26)?;
        self.x64_cmpxchg8b_pair(Register::Gpr(3), Register::Gpr(1), 24)?;
        if self.is_soft_mmu(instruction.pc) {
            if !self.x64_guest_address(instruction, address, 8)? {
                return Ok(());
            }
        } else if !self.x64_memory_address(instruction, address, 8)? {
            return Ok(());
        }
        dynasm!(self.code; .arch aarch64; mov x23, x16);

        let op = atomic::AtomicOp {
            instruction,
            width: Width::Double,
            locked,
            preserve,
        };
        let kind = X64AtomicKind::Cmpxchg8b { old: 25 };
        self.x64_atomic_dispatch(
            op,
            |this| this.x64_cmpxchg8b_aligned(op, kind),
            |this, cross_4k| {
                this.x64_atomic_unaligned_fallback(
                    op,
                    kind,
                    24,
                    cross_4k,
                    |this| dynasm!(this.code; .arch aarch64; cmp x26, x25; csel x24, x24, x25, eq),
                    |this| this.x64_cmpxchg8b_finish(instruction, X64AtomicOutcome::Always),
                )
            },
        )
    }

    fn x64_cmpxchg8b_aligned(
        &mut self,
        op: atomic::AtomicOp<'_>,
        kind: X64AtomicKind,
    ) -> Result<(), CompileError> {
        if self.native_lse {
            dynasm!(self.code; .arch aarch64; mov x25, x26);
            self.checkpoint(Pc::Guest(op.instruction.pc), op.preserve, true);
            self.x64_cas(Width::Double, 26, 24, 23);
            self.x64_atomic_completion(
                op.instruction,
                X64AtomicKind::Cmpxchg8b { old: 26 },
                X64AtomicOutcome::Always,
                Width::Double,
            );
            self.x64_atomic_fence(op.locked);

            dynasm!(self.code; .arch aarch64; mov x17, x26);
            self.x64_atomic_completion(
                op.instruction,
                X64AtomicKind::Cmpxchg8b { old: 17 },
                X64AtomicOutcome::Always,
                Width::Double,
            );
            dynasm!(self.code; .arch aarch64; mov x26, x25; mov x25, x17);
            self.x64_cmpxchg8b_finish(op.instruction, X64AtomicOutcome::Always)?;
        } else {
            self.x64_atomic_llsc_loop(
                op,
                kind,
                16,
                |_| {},
                |this| dynasm!(this.code; .arch aarch64; cmp x26, x25; csel x16, x24, x25, eq),
            );
            self.x64_cmpxchg8b_finish(op.instruction, X64AtomicOutcome::Store { status: 17 })?;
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
