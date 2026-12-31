use super::*;
use crate::ir::{ExitKind, Operation, Value};

impl Scanner {
    pub(super) fn new(
        entry: u64,
        source: Source,
        features: A64Features,
        budget: usize,
        partial: bool,
        instructions: Vec<Instruction>,
    ) -> Self {
        let bounds = instructions
            .iter()
            .fold(entry..entry, |range, instruction| {
                range.start.min(instruction.pc)..range.end.max(instruction.next_pc())
            });
        // 预留一个典型区域的节点数，扫描中不反复扩容。
        let mut index = HashMap::with_capacity_and_hasher(128, Fast::default());
        index.extend(
            instructions
                .iter()
                .enumerate()
                .map(|(node, instruction)| (instruction.pc, node)),
        );
        Self {
            entry,
            source,
            features,
            budget,
            partial,
            exclusive: instructions.iter().any(Self::opens),
            index,
            nodes: instructions,
            seen: HashSet::with_capacity_and_hasher(128, Fast::default()),
            pending: vec![(entry, false)],
            deferred: BTreeSet::new(),
            continuations: BTreeSet::new(),
            bounds,
        }
    }

    pub(super) fn opens(instruction: &Instruction) -> bool {
        matches!(
            instruction.operation,
            Operation::ExclusiveLoad { .. } | Operation::ExclusiveLoadPair { .. }
        )
    }

    pub(super) fn terminal(instruction: &Instruction) -> bool {
        match instruction.operation {
            Operation::Exit { condition, .. } => Self::constant_condition(condition) == Some(true),
            Operation::X64Call { .. } | Operation::X64Return { .. } | Operation::X64Jump { .. } => {
                true
            }
            _ => false,
        }
    }

    pub(super) fn unsupported(&self, pc: u64, detail: impl Into<String>) -> DecodeError {
        DecodeError::Unsupported {
            isa: self.source.isa(),
            pc,
            detail: detail.into(),
        }
    }

    pub(super) fn decode_failure(pc: u64, error: &DecodeError) -> Instruction {
        Instruction {
            pc,
            length: 4,
            x64_isa: crate::ir::X64Isa::Base,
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

    fn span(&self, pc: u64, length: u8) -> Result<u64, DecodeError> {
        let end = pc
            .checked_add(u64::from(length))
            .ok_or_else(|| self.unsupported(pc, "源码地址范围溢出"))?;
        Ok(self.bounds.end.max(end) - self.bounds.start.min(pc))
    }

    fn include(&mut self, pc: u64, length: u8) {
        self.bounds.start = self.bounds.start.min(pc);
        self.bounds.end = self.bounds.end.max(pc + u64::from(length));
    }

    /// PC 定位真实来源；每个 (PC, monitor 活跃) 状态只分析一次。
    pub(super) fn run(&mut self) -> Result<Option<u64>, DecodeError> {
        while let Some((pc, active)) = self.pending.pop() {
            if self.seen.contains(&(pc, active)) {
                continue;
            }
            let isa = self.source.isa();
            let minimum = if isa == Isa::A64 { 4 } else { 1 };
            let available = self
                .source
                .bytes_at(pc)
                .filter(|bytes| bytes.len() >= usize::from(minimum));
            if available.is_none() && !active {
                continue;
            }
            if self.span(pc, minimum)? > self.budget as u64 {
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
                self.include(pc, minimum);
                continue;
            };
            let instruction = if let Some(&node) = self.index.get(&pc) {
                self.nodes[node].clone()
            } else {
                match decode(isa, bytes, pc, self.features) {
                    Ok(instruction) => instruction,
                    Err(error) if isa.is_x86_family() => {
                        self.seen.insert((pc, active));
                        if pc != self.entry {
                            continue; // 后继的截断或未实现指令在实际到达时冷处理。
                        }
                        if !self.partial && matches!(error, DecodeError::Truncated { .. }) {
                            return Ok(Some(pc + bytes.len() as u64));
                        }
                        return Err(error);
                    }
                    Err(error) => Self::decode_failure(pc, &error),
                }
            };
            self.seen.insert((pc, active));
            if self.span(pc, instruction.length)? > self.budget as u64 {
                continue;
            }
            if !self.exclusive && Self::opens(&instruction) {
                // 普通扩图在新 LDXR 前冷切，不扩大整个产物的别名借用范围。
                // 记录 seen 防止重复译码，但不发布节点、字节或 ready deferred。
                continue;
            }
            self.edges(&instruction, active);
            self.include(pc, instruction.length);
            if let std::collections::hash_map::Entry::Vacant(entry) = self.index.entry(pc) {
                entry.insert(self.nodes.len());
                self.nodes.push(instruction);
            }
        }
        Ok(None)
    }

    pub(super) fn finish(mut self) -> Result<Block, DecodeError> {
        let seen = |pc: u64| self.seen.contains(&(pc, false)) || self.seen.contains(&(pc, true));
        let continuations = self
            .continuations
            .into_iter()
            .filter(|next| self.index.contains_key(next) && seen(*next))
            .collect();
        self.nodes.retain(|instruction| seen(instruction.pc));
        self.nodes.sort_by_cached_key(|instruction| instruction.pc);
        Block::from_nodes(
            &self.source,
            self.entry,
            self.nodes,
            self.deferred.into_iter().collect(),
            continuations,
        )
    }
}
