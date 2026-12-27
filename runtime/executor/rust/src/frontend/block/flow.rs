use super::*;
use crate::ir::{Condition, ExitKind, Operation, Register, Value};

impl Scanner {
    pub(super) fn constant_condition(condition: Option<Condition>) -> Option<bool> {
        match condition {
            None | Some(Condition::A64(14 | 15)) => Some(true),
            Some(
                Condition::Zero {
                    register: Register::Zero,
                    nonzero,
                    ..
                }
                | Condition::Bit {
                    register: Register::Zero,
                    nonzero,
                    ..
                },
            ) => Some(!nonzero),
            _ => None,
        }
    }

    pub(super) fn edges(&mut self, instruction: &Instruction, active: bool) {
        let next = instruction.next_pc_for(self.source.isa());
        match instruction.operation {
            Operation::ExclusiveLoad { .. } | Operation::ExclusiveLoadPair { .. } => {
                self.pending.push((next, true))
            }
            Operation::ExclusiveStore { .. }
            | Operation::ExclusiveStorePair { .. }
            | Operation::ClearExclusive { .. } => self.pending.push((next, false)),
            Operation::Exit {
                kind,
                target,
                condition,
            } => {
                let constant = Self::constant_condition(condition);
                if !self.exclusive
                    && !active
                    && kind == ExitKind::Call
                    && condition.is_none()
                    && let Value::Immediate(target) = target
                    && self.index.contains_key(&target)
                {
                    self.continuations.insert(next);
                    self.pending.push((next, false));
                }
                if constant != Some(false)
                    && kind == ExitKind::Jump
                    && let Value::Immediate(target) = target
                    && (active || !self.exclusive || self.index.contains_key(&target))
                {
                    self.pending.push((target, active));
                }
                if constant != Some(true) {
                    self.pending.push((next, active));
                }
            }
            Operation::X86(crate::ir::X86Operation::Loop { target, .. }) => {
                self.pending.push((target, active));
                self.pending.push((next, active));
            }
            Operation::X64Call { .. } | Operation::X64Return { .. } | Operation::X64Jump { .. } => {
            }
            _ => self.pending.push((next, active)),
        }
    }
}
