//! x64 原子提交的共用访存原语与恢复记录；各指令族使用同一个 Compiler。
#![expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
mod cmpxchg;
mod exclusive;
mod locked_binary;
mod locked_carry;
mod locked_unary;
mod resume;
pub(in crate::backend) use resume::AtomicResume;
mod wide;
mod xadd;
mod xchg;

use super::*;
use crate::backend::control::range::ConditionalBranch;
use crate::recovery::{X64AtomicCompletion, X64AtomicKind, X64AtomicOutcome};
use crate::state::NativeControl;

impl Compiler {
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

    pub(super) fn x64_atomic_completion(
        &mut self,
        instruction: &Instruction,
        kind: X64AtomicKind,
        outcome: X64AtomicOutcome,
        width: Width,
    ) {
        let layout = self.layout(Layout {
            complete_atomic: Some(Box::new(X64AtomicCompletion {
                pc: instruction.pc,
                next_pc: instruction.next_pc(),
                kind,
                outcome,
                width,
            })),
            ..Layout::default()
        });
        self.checkpoint(Pc::Guest(instruction.next_pc()), layout, false);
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
