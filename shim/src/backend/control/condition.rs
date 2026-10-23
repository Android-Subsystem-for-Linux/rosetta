//! 将共享条件降为真实寄存器上的 A64 分支；所有距离处理使用同一发射入口。
use super::range::ConditionalBranch;
use crate::{
    backend::{CompileError, Compiler},
    ir::*,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmLabelApi};

impl Compiler {
    pub(super) fn condition(
        &mut self,
        condition: Condition,
        taken: DynamicLabel,
    ) -> Result<(), CompileError> {
        match condition {
            Condition::A64(condition) => self.native_condition(condition, taken),
            Condition::Zero {
                register,
                wide,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                self.zero_condition(register, wide, nonzero, taken);
            }
            Condition::Bit {
                register,
                bit,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                self.conditional_branch(
                    ConditionalBranch::Bit {
                        register,
                        bit,
                        nonzero,
                    },
                    taken,
                );
            }
            Condition::X64(condition) => self.x64_condition(condition, taken)?,
        }
        Ok(())
    }

    pub(in crate::backend) fn zero_condition(
        &mut self,
        register: u8,
        wide: bool,
        nonzero: bool,
        taken: DynamicLabel,
    ) {
        self.conditional_branch(
            ConditionalBranch::Zero {
                register,
                wide,
                nonzero,
            },
            taken,
        );
    }

    fn native_condition(&mut self, condition: u8, taken: DynamicLabel) {
        if condition < 14 {
            self.conditional_branch(ConditionalBranch::Flags(condition), taken);
        } else {
            dynasm!(self.code; .arch aarch64; b =>taken);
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
                self.conditional_branch(
                    ConditionalBranch::Bit {
                        register: 16,
                        bit: 0,
                        nonzero: condition == 11,
                    },
                    taken,
                );
            }
            12 => self.native_condition(11, taken),
            13 => self.native_condition(10, taken),
            14 => self.native_condition(13, taken),
            15 => self.native_condition(12, taken),
            _ => return Err(CompileError::Unsupported("x64 condition code")),
        }
        Ok(())
    }
}
