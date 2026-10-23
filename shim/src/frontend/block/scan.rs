use super::*;
use crate::ir::{BarrierOp, CacheOp, ExitKind, Operation, Value};

impl Scanner {
    pub(super) fn new(
        entry: u64,
        source: Source,
        features: A64Features,
        budget: usize,
        partial: bool,
        instructions: Vec<Instruction>,
    ) -> Self {
        Self {
            entry,
            source,
            features,
            budget,
            partial,
            exclusive: instructions.iter().any(Self::opens),
            nodes: instructions
                .into_iter()
                .map(|instruction| (instruction.pc, instruction))
                .collect(),
            seen: BTreeSet::new(),
            pending: vec![(entry, false)],
            deferred: BTreeSet::new(),
            continuations: BTreeSet::new(),
        }
    }

    pub(super) fn opens(instruction: &Instruction) -> bool {
        matches!(instruction.operation, Operation::ExclusiveLoad { .. })
    }

    pub(super) fn terminal(instruction: &Instruction) -> bool {
        match instruction.operation {
            Operation::Exit { condition, .. } => Self::constant_condition(condition) == Some(true),
            Operation::Cache {
                kind: CacheOp::InvalidateInstruction,
                ..
            }
            | Operation::Barrier {
                kind: BarrierOp::Isb,
                ..
            } => true,
            _ => false,
        }
    }

    pub(super) fn unsupported(&self, pc: u64, detail: impl Into<String>) -> DecodeError {
        DecodeError::Unsupported {
            isa: Isa::A64,
            pc,
            detail: detail.into(),
        }
    }

    pub(super) fn decode_failure(pc: u64, error: DecodeError) -> Instruction {
        Instruction {
            pc,
            length: 4,
            operation: Operation::Exit {
                kind: if matches!(error, DecodeError::Invalid { .. }) {
                    ExitKind::UndefinedInstruction
                } else {
                    ExitKind::UnsupportedInstruction
                },
                target: Value::Immediate(pc),
                condition: None,
            },
        }
    }

    fn span(&self, pc: u64) -> Result<u64, DecodeError> {
        let end = pc
            .checked_add(4)
            .ok_or_else(|| self.unsupported(pc, "源码地址范围溢出"))?;
        let first = self
            .nodes
            .first_key_value()
            .map_or(self.entry, |(&pc, _)| pc)
            .min(self.deferred.first().copied().unwrap_or(pc));
        let last = self
            .nodes
            .last_key_value()
            .map_or(self.entry + 4, |(_, instruction)| instruction.next_pc())
            .max(self.deferred.last().map_or(end, |pc| pc + 4));
        Ok(last.max(end) - first.min(pc))
    }

    /// PC 定位真实来源；每个 (PC, monitor 活跃) 状态只分析一次。
    pub(super) fn run(&mut self) -> Result<Option<u64>, DecodeError> {
        while let Some((pc, active)) = self.pending.pop() {
            if self.seen.contains(&(pc, active)) {
                continue;
            }
            let available = self.source.bytes_at(pc).filter(|bytes| bytes.len() >= 4);
            if available.is_none() && !active {
                continue;
            }
            if self.span(pc)? > self.budget as u64 {
                if active {
                    return Err(self.unsupported(
                        pc,
                        format!("独占区域超过 {} 字节取码跨度预算", self.budget),
                    ));
                }
                continue; // 已闭合的普通后继留给冷分派，不因整页预读扩大预算。
            }
            let Some(bytes) = available else {
                if !self.partial {
                    return Ok(Some(pc));
                }
                self.deferred.insert(pc);
                continue;
            };
            let instruction = if let Some(instruction) = self.nodes.get(&pc) {
                instruction.clone()
            } else {
                match decode(Isa::A64, bytes, pc, self.features) {
                    Ok(instruction) => instruction,
                    Err(error) => Self::decode_failure(pc, error),
                }
            };
            self.seen.insert((pc, active));
            if !self.exclusive && Self::opens(&instruction) {
                // 普通扩图在新 LDXR 前冷切，不扩大整个产物的别名借用范围。
                // 记录 seen 防止重复译码，但不发布节点、字节或 ready deferred。
                continue;
            }
            self.edges(&instruction, active);
            self.nodes.insert(pc, instruction);
        }
        Ok(None)
    }

    pub(super) fn finish(mut self) -> Result<Block, DecodeError> {
        self.nodes
            .retain(|pc, _| self.seen.contains(&(*pc, false)) || self.seen.contains(&(*pc, true)));
        let continuations = self
            .continuations
            .into_iter()
            .filter(|next| self.nodes.contains_key(next))
            .collect();
        Block::from_nodes(
            self.source,
            self.entry,
            self.nodes.into_values().collect(),
            self.deferred.into_iter().collect(),
            continuations,
        )
    }
}
