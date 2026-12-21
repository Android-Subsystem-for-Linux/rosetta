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
            Operation::X64Call { .. } | Operation::X64Return { .. } | Operation::X64Jump { .. } => {
            }
            _ => self.pending.push((next, active)),
        }
    }
}

fn prefix_edge(operation: &Operation) -> (bool, Option<u64>) {
    match *operation {
        Operation::Exit {
            kind,
            target,
            condition,
        } => {
            let constant = Scanner::constant_condition(condition);
            let falls_through = constant != Some(true);
            let branch_target = if constant != Some(false)
                && kind == ExitKind::Jump
                && let Value::Immediate(target) = target
            {
                Some(target)
            } else {
                None
            };
            (falls_through, branch_target)
        }
        Operation::X64Call { .. } | Operation::X64Return { .. } | Operation::X64Jump { .. } => {
            (false, None)
        }
        _ => (true, None),
    }
}

struct PrefixScan {
    isa: Isa,
    got: usize,
    page_rem: usize,
    min_instructions: usize,
    reachable: u16,
    exclusive: bool,
    count: usize,
    has_external_branch: bool,
}

impl PrefixScan {
    fn decode_cutoff(&self, error: &DecodeError, off: usize) -> Option<usize> {
        if off == 0 {
            return None;
        }
        match self.isa {
            Isa::A64 => {
                let end = off + 4;
                if end >= self.got || (self.reachable & (1u16 << end)) != 0 {
                    return None;
                }
                let has_other = self.has_external_branch || (self.reachable >> end) != 0;
                (self.count + 1 >= self.min_instructions || has_other).then_some(end)
            }
            Isa::X64 => {
                if matches!(error, DecodeError::Truncated { .. }) && self.got < self.page_rem {
                    None
                } else {
                    let after = self.reachable.checked_shr((off + 1) as u32).unwrap_or(0);
                    let has_other = self.has_external_branch || after != 0;
                    (self.count >= self.min_instructions || has_other).then_some(off)
                }
            }
        }
    }

    fn has_branch_after(&self, offset: usize) -> bool {
        let after = self.reachable.checked_shr((offset + 1) as u32).unwrap_or(0);
        self.has_external_branch || after != 0
    }
}

impl Block {
    /// 在预扫描短前缀（至多 16 B，受页余量 `page_rem` 裁剪）内定位提前结束的入口连续段长度；
    /// 若入口段覆盖整个前缀、或纯直线指令数不足 `min_instructions` 且无外部控制流分支则返回 `None`。
    pub fn short_prefix_len(
        isa: Isa,
        entry: u64,
        prefix: &[u8],
        page_rem: usize,
        features: A64Features,
        min_instructions: usize,
    ) -> Option<usize> {
        let got = prefix.len();
        let min_bytes = if isa == Isa::A64 { 4 } else { 1 };
        if got <= min_bytes || got > 16 {
            return None;
        }
        let mut scan = PrefixScan {
            isa,
            got,
            page_rem,
            min_instructions,
            reachable: 1,
            exclusive: false,
            count: 0,
            has_external_branch: false,
        };
        let mut off = 0usize;
        while off < got {
            if (scan.reachable & (1u16 << off)) == 0 {
                return None;
            }
            let pc = entry.wrapping_add(off as u64);
            let instruction = match decode(isa, &prefix[off..], pc, features) {
                Ok(instruction) => instruction,
                Err(error) => return scan.decode_cutoff(&error, off),
            };
            let is_exclusive_load = Scanner::opens(&instruction);
            if off == 0 && is_exclusive_load {
                scan.exclusive = true;
            } else if !scan.exclusive && is_exclusive_load {
                return (scan.count >= min_instructions || scan.has_branch_after(off))
                    .then_some(off);
            }
            let end = off + usize::from(instruction.length);
            scan.count += 1;
            let (falls_through, branch_target) = prefix_edge(&instruction.operation);
            if let Some(target) = branch_target {
                if let Some(delta) = target.checked_sub(entry)
                    && (delta as usize) < got
                {
                    scan.reachable |= 1u16 << (delta as usize);
                } else {
                    scan.has_external_branch = true;
                }
            }
            if end >= got {
                return None;
            }
            if falls_through {
                scan.reachable |= 1u16 << end;
            } else if (scan.reachable & (1u16 << end)) == 0 {
                let has_other = scan.has_external_branch || (scan.reachable >> end) != 0;
                return (scan.count >= min_instructions || has_other).then_some(end);
            }
            off = end;
        }
        None
    }
}
