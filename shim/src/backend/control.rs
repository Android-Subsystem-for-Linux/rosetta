//! 内部跳转、条件分支和发布完整状态的冷出口。

use super::{CompileError, Compiler};
use crate::{
    ir::*,
    recovery::{Binding, Layout, Location, Pc},
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

#[expect(
    clippy::useless_conversion,
    reason = "dynasm dynamic register operands generate conversions"
)]
impl Compiler {
    pub(super) fn branch(
        &mut self,
        instruction: &Instruction,
        kind: ExitKind,
        target: Value,
        condition: Option<Condition>,
    ) -> Result<(), CompileError> {
        if self.isa == Isa::X64 && matches!(kind, ExitKind::Call | ExitKind::Return) {
            return Err(CompileError::Unsupported("x64 call/ret"));
        }
        if kind == ExitKind::Jump
            && let Value::Immediate(target_pc) = target
            && let Some(label) = self.labels.get(&target_pc).copied()
        {
            if let Some(condition) = condition {
                self.condition(condition, label)?;
            } else {
                dynasm!(self.code; .arch aarch64; b =>label);
            }
            return Ok(());
        }
        let fallthrough = self.code.new_dynamic_label();
        if let Some(condition) = condition {
            let taken = self.code.new_dynamic_label();
            self.condition(condition, taken)?;
            dynasm!(self.code; .arch aarch64; b =>fallthrough; =>taken);
        }
        if matches!(kind, ExitKind::Jump)
            && let Value::Immediate(target_pc) = target
            && let Some(label) = self.labels.get(&target_pc)
        {
            let label = *label;
            dynasm!(self.code; .arch aarch64; b =>label);
        } else if kind == ExitKind::Call {
            let target = self.read(target, 16)?;
            self.store64(target, Frame::PC);
            let layout = self.layout(Layout {
                bindings: vec![Binding {
                    register: Register::Gpr(30),
                    location: Location::Constant(instruction.next_pc()),
                }],
                complete_binary: None,
            });
            self.checkpoint(Pc::Target, layout, false);
            self.constant(30, instruction.next_pc());
            self.exit_saved(kind, instruction.length);
        } else {
            self.exit(kind, target, instruction.length)?;
        }
        self.code.dynamic_label(fallthrough);
        Ok(())
    }

    fn condition(&mut self, condition: Condition, taken: DynamicLabel) -> Result<(), CompileError> {
        match condition {
            Condition::A64(condition) => self.native_condition(condition, taken),
            Condition::Zero {
                register,
                wide,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                match (wide, nonzero) {
                    (true, false) => dynasm!(self.code; .arch aarch64; cbz X(register), =>taken),
                    (true, true) => dynasm!(self.code; .arch aarch64; cbnz X(register), =>taken),
                    (false, false) => dynasm!(self.code; .arch aarch64; cbz W(register), =>taken),
                    (false, true) => dynasm!(self.code; .arch aarch64; cbnz W(register), =>taken),
                }
            }
            Condition::Bit {
                register,
                bit,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                if nonzero {
                    dynasm!(self.code; .arch aarch64; tbnz X(register), u32::from(bit), =>taken);
                } else {
                    dynasm!(self.code; .arch aarch64; tbz X(register), u32::from(bit), =>taken);
                }
            }
            Condition::X64(condition) => self.x64_condition(condition, taken)?,
        }
        Ok(())
    }

    fn native_condition(&mut self, condition: u8, taken: DynamicLabel) {
        match condition {
            0 => dynasm!(self.code; .arch aarch64; b.eq =>taken),
            1 => dynasm!(self.code; .arch aarch64; b.ne =>taken),
            2 => dynasm!(self.code; .arch aarch64; b.cs =>taken),
            3 => dynasm!(self.code; .arch aarch64; b.cc =>taken),
            4 => dynasm!(self.code; .arch aarch64; b.mi =>taken),
            5 => dynasm!(self.code; .arch aarch64; b.pl =>taken),
            6 => dynasm!(self.code; .arch aarch64; b.vs =>taken),
            7 => dynasm!(self.code; .arch aarch64; b.vc =>taken),
            8 => dynasm!(self.code; .arch aarch64; b.hi =>taken),
            9 => dynasm!(self.code; .arch aarch64; b.ls =>taken),
            10 => dynasm!(self.code; .arch aarch64; b.ge =>taken),
            11 => dynasm!(self.code; .arch aarch64; b.lt =>taken),
            12 => dynasm!(self.code; .arch aarch64; b.gt =>taken),
            13 => dynasm!(self.code; .arch aarch64; b.le =>taken),
            _ => dynasm!(self.code; .arch aarch64; b =>taken),
        }
    }

    fn x64_condition(&mut self, condition: u8, taken: DynamicLabel) -> Result<(), CompileError> {
        // 当前直通条件仅接受本基本块内已经产生的 NZCV，入口条件不猜测。
        let kind = self
            .known_flags
            .ok_or(CompileError::Unsupported("x64 incoming deferred condition"))?;
        let carry = if kind == Binary::Sub { 3 } else { 2 };
        match condition {
            0 => self.native_condition(6, taken),
            1 => self.native_condition(7, taken),
            2 => {
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry, taken);
                }
            }
            3 => {
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry ^ 1, taken);
                } else {
                    dynasm!(self.code; .arch aarch64; b =>taken);
                }
            }
            4 => self.native_condition(0, taken),
            5 => self.native_condition(1, taken),
            6 => {
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry, taken);
                }
                self.native_condition(0, taken);
            }
            7 => {
                let skip = self.code.new_dynamic_label();
                if matches!(kind, Binary::Add | Binary::Sub) {
                    self.native_condition(carry, skip);
                }
                self.native_condition(1, taken);
                self.code.dynamic_label(skip);
            }
            8 => self.native_condition(4, taken),
            9 => self.native_condition(5, taken),
            10 | 11 => {
                dynasm!(self.code; .arch aarch64; eor x16, x21, x21, LSR 4; eor x16, x16, x16, LSR 2; eor x16, x16, x16, LSR 1);
                if condition == 10 {
                    dynasm!(self.code; .arch aarch64; tbz x16, 0, =>taken);
                } else {
                    dynasm!(self.code; .arch aarch64; tbnz x16, 0, =>taken);
                }
            }
            12 => self.native_condition(11, taken),
            13 => self.native_condition(10, taken),
            14 => self.native_condition(13, taken),
            15 => self.native_condition(12, taken),
            _ => return Err(CompileError::Unsupported("x64 condition code")),
        }
        Ok(())
    }

    pub(super) fn exit(
        &mut self,
        kind: ExitKind,
        target: Value,
        length: u8,
    ) -> Result<(), CompileError> {
        if let ExitKind::CacheInvalidate { address } = kind
            && (self.isa != Isa::A64
                || !matches!(address, Register::Gpr(0..=30) | Register::Zero)
                || length != 4)
        {
            return Err(CompileError::Unsupported("IC IVAU exit operand"));
        }
        let target = self.read(target, 16)?;
        self.store64(target, Frame::PC);
        self.exit_saved(kind, length);
        Ok(())
    }

    fn exit_saved(&mut self, kind: ExitKind, length: u8) {
        self.constant(17, kind.encode(length));
        self.store64(17, Frame::EXIT);
        self.checkpoint(Pc::Exit, 0, false);
        let stop = self.stop;
        dynasm!(self.code; .arch aarch64; b =>stop);
    }
}
