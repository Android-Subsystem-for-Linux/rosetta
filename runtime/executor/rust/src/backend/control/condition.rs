//! 将共享条件降为真实寄存器上的 A64 分支；所有距离处理使用同一发射入口。
mod x64;
mod x64_deferred;
mod x64_extended;

use super::range::ConditionalBranch;
use crate::{
    backend::{CompileError, Compiler},
    ir::*,
    recovery::Pc,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

const CF: u64 = 1;
const PF: u64 = 1 << 2;
const ZF: u64 = 1 << 6;
const SF: u64 = 1 << 7;
const OF: u64 = 1 << 11;

pub(in crate::backend) struct DeferredCondition {
    entry: DynamicLabel,
    condition: u8,
    continuation: DynamicLabel,
    pc: Pc,
    layout: u32,
}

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
                width,
                nonzero,
            } => {
                let register = self.read(Value::Register(register), 16)?;
                match width {
                    Width::Double => self.zero_condition(register, true, nonzero, taken),
                    Width::Word => self.zero_condition(register, false, nonzero, taken),
                    Width::Half | Width::Byte => {
                        let mask = width.mask() as u32;
                        dynasm!(self.code; .arch aarch64; and w16, W(register), mask);
                        self.zero_condition(16, false, nonzero, taken);
                    }
                }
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
}
