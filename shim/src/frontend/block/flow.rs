use super::*;
use crate::ir::{BarrierOp, CacheOp, Condition, ExitKind, Operation, Register, Value};

impl Scanner {
    pub(super) fn edges(&mut self, instruction: &Instruction, active: bool) {
        let next = instruction.next_pc();
        match instruction.operation {
            Operation::ExclusiveLoad { .. } => self.pending.push((next, true)),
            Operation::ExclusiveStore { .. } | Operation::ClearExclusive { .. } => {
                self.pending.push((next, false))
            }
            Operation::Exit {
                kind,
                target,
                condition,
            } => {
                let constant = match condition {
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
                };
                if constant != Some(false)
                    && kind == ExitKind::Jump
                    && let Value::Immediate(target) = target
                    && (active || self.nodes.contains_key(&target))
                {
                    self.pending.push((target, active));
                }
                if constant != Some(true) {
                    self.pending.push((next, active));
                }
            }
            Operation::Cache {
                kind: CacheOp::InvalidateInstruction,
                ..
            }
            | Operation::Barrier {
                kind: BarrierOp::Isb,
                ..
            } => (),
            _ => self.pending.push((next, active)),
        }
    }
}
