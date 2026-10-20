//! 有界控制流区域：图节点以 PC 和内联调用上下文共同标识。
#![forbid(unsafe_code)]

use super::*;

pub(super) const MAX_INSTRUCTIONS: usize = 256;
const MAX_INLINE_DEPTH: usize = 8;
const MAX_INLINE_OCCURRENCES: usize = 4;

/// 源码由调用者提供。缺少某个实际代码段时返回请求，不在翻译层读内存。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionGoal {
    Trace(Option<GuestPc>),
    Loop,
    Return(GuestPc),
}

pub enum RegionCompilation {
    NeedSource(GuestPc),
    Ready(Box<Emission>),
    NoRegion(Vec<SourceRange>),
}

pub fn compile_region(
    pc: GuestPc,
    primary: &[u32],
    sources: &[SourceRange],
    goal: RegionGoal,
    entry: EntryContract,
    geometry: Geometry,
    check_source: bool,
) -> Result<RegionCompilation, CompileError> {
    let preferred = match goal {
        RegionGoal::Trace(target) => target,
        RegionGoal::Loop | RegionGoal::Return(_) => None,
    };
    let root = DecodedBlock::new(pc, primary);
    // A speculative return trace must leave an ordinary RET at this PC.
    if matches!(goal, RegionGoal::Return(_))
        && root.words().len() == 1
        && matches!(
            root.instruction(0).action,
            Action::Branch(Branch::Indirect {
                returning: true,
                ..
            })
        )
    {
        return Ok(RegionCompilation::NoRegion(vec![SourceRange::new(
            pc,
            root.words().to_vec(),
        )]));
    }
    if root.words().is_empty() || root.region.exclusive {
        return Ok(RegionCompilation::NoRegion(if root.words().is_empty() {
            Vec::new()
        } else {
            vec![SourceRange::new(pc, root.words().to_vec())]
        }));
    }
    if preferred.is_none()
        && is_self_loop(
            pc,
            &(0..root.words().len())
                .map(|index| root.instruction(index).clone())
                .collect::<Vec<_>>(),
        )
    {
        return Ok(RegionCompilation::NoRegion(vec![SourceRange::new(
            pc,
            root.words().to_vec(),
        )]));
    }
    let mut region = HotRegion {
        pc,
        primary: root.words(),
        sources,
        preferred,
        goal,
        return_target: if let RegionGoal::Return(pc) = goal {
            Some(pc)
        } else {
            None
        },
        resume_calls: !check_source,
        nodes: Vec::new(),
        indices: BTreeMap::new(),
        used: BTreeMap::new(),
        considered: BTreeMap::new(),
        instructions: 0,
        savings: 0,
    };
    if goal == RegionGoal::Loop {
        // The candidate is selected for its taken backedge. If that edge
        // immediately enters a call, this policy cannot form its loop;
        // do not walk unrelated exit code to reach the same conclusion.
        let back = match root.instruction(root.words().len() - 1).action {
            Action::Branch(
                Branch::Condition { target, .. }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => Some(target),
            _ => None,
        };
        if let Some(target) = back {
            let Some(words) = region.snapshot(target) else {
                return Ok(RegionCompilation::NeedSource(GuestPc(target)));
            };
            if let Some(&word) = words.first()
                && matches!(
                    isa::decode(word, target).action,
                    Action::Branch(
                        Branch::Direct { link: true, .. } | Branch::Indirect { link: true, .. }
                    )
                )
            {
                let mut dependencies = vec![SourceRange::new(pc, root.words().to_vec())];
                dependencies.push(SourceRange::new(GuestPc(target), vec![word]));
                return Ok(RegionCompilation::NoRegion(dependencies));
            }
        }
    }
    if let Err(pc) = region.visit(NodeKey {
        pc: pc.0,
        calls: Vec::new(),
    }) {
        return Ok(RegionCompilation::NeedSource(pc));
    }
    if region.savings == 0 || (goal == RegionGoal::Loop && !region.closes_root_cycle()) {
        let mut sources = vec![SourceRange::new(pc, region.primary.to_vec())];
        sources.extend(region.ranges_after_primary(&region.considered));
        return Ok(RegionCompilation::NoRegion(sources));
    }
    match region.emit(entry, geometry, check_source) {
        Ok(emission) => Ok(RegionCompilation::Ready(Box::new(emission))),
        Err(CompileError::Registers) => {
            let mut sources = vec![SourceRange::new(pc, region.primary.to_vec())];
            sources.extend(region.ranges_after_primary(&region.considered));
            Ok(RegionCompilation::NoRegion(sources))
        }
        Err(error) => Err(error),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Call {
    callee: u64,
    continuation: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct NodeKey {
    pc: u64,
    calls: Vec<Call>,
}
#[derive(Clone, Copy)]
struct Edge {
    pc: GuestPc,
    node: Option<usize>,
}
struct Node {
    instructions: Vec<Decoded>,
    flow: Flow,
}
enum Flow {
    Exit,
    Next(Edge),
    Conditional {
        taken: Edge,
        next: Edge,
    },
    Call {
        target: Edge,
    },
    ExternalCall {
        next: Edge,
    },
    Guard {
        target: Edge,
        reg: Reg,
        link: bool,
        clear_returns: bool,
    },
}
impl Flow {
    fn edges(&self) -> [Option<Edge>; 2] {
        match *self {
            Self::Exit => [None, None],
            Self::Next(edge)
            | Self::Call { target: edge }
            | Self::ExternalCall { next: edge }
            | Self::Guard { target: edge, .. } => [Some(edge), None],
            Self::Conditional { taken, next } => [Some(taken), Some(next)],
        }
    }
}
struct HotRegion<'a> {
    pc: GuestPc,
    primary: &'a [u32],
    sources: &'a [SourceRange],
    preferred: Option<GuestPc>,
    goal: RegionGoal,
    return_target: Option<GuestPc>,
    resume_calls: bool,
    nodes: Vec<Node>,
    indices: BTreeMap<NodeKey, usize>,
    used: BTreeMap<u64, u32>,
    considered: BTreeMap<u64, u32>,
    instructions: usize,
    savings: usize,
}
impl HotRegion<'_> {
    fn closes_root_cycle(&self) -> bool {
        self.nodes.iter().any(|node| {
            node.flow
                .edges()
                .into_iter()
                .flatten()
                .any(|edge| edge.node == Some(0))
        })
    }
    fn ranges_after_primary(&self, words: &BTreeMap<u64, u32>) -> Vec<SourceRange> {
        let primary_end = self.pc.0 as u128 + self.primary.len() as u128 * 4;
        let mut sources = Vec::new();
        let mut current: Option<(u64, Vec<u32>)> = None;
        for (&pc, &word) in words {
            if pc as u128 >= self.pc.0 as u128 && (pc as u128) < primary_end {
                continue;
            }
            if let Some((start, words)) = &mut current
                && *start as u128 + words.len() as u128 * 4 == pc as u128
            {
                words.push(word);
            } else {
                if let Some((start, words)) = current.take() {
                    sources.push(SourceRange::new(GuestPc(start), words));
                }
                current = Some((pc, vec![word]));
            }
        }
        if let Some((start, words)) = current {
            sources.push(SourceRange::new(GuestPc(start), words));
        }
        sources
    }
    fn snapshot(&self, pc: u64) -> Option<&[u32]> {
        if let Some(index) = pc
            .checked_sub(self.pc.0)
            .filter(|delta| delta & 3 == 0)
            .and_then(|delta| usize::try_from(delta / 4).ok())
            .filter(|index| *index < self.primary.len())
        {
            return Some(&self.primary[index..]);
        }
        self.sources.iter().find_map(|source| {
            let index = pc.checked_sub(source.pc.0).filter(|delta| delta & 3 == 0)? / 4;
            let index = usize::try_from(index).ok()?;
            (index < source.words.len()).then(|| &source.words[index..])
        })
    }
    fn edge(&mut self, pc: u64, calls: Vec<Call>) -> Result<Edge, GuestPc> {
        let node = if pc & 3 == 0 {
            self.visit(NodeKey { pc, calls })?
        } else {
            None
        };
        Ok(Edge {
            pc: GuestPc(pc),
            node,
        })
    }
    fn can_inline(&self, key: &NodeKey, target: u64) -> bool {
        key.calls.len() < MAX_INLINE_DEPTH
            && usize::from(self.pc.0 == target)
                + key
                    .calls
                    .iter()
                    .filter(|call| call.callee == target)
                    .count()
                < MAX_INLINE_OCCURRENCES
    }
    fn external_call(&mut self, next_pc: u64, calls: Vec<Call>) -> Result<Flow, GuestPc> {
        if self.resume_calls {
            let next = self.edge(next_pc, calls)?;
            if next.node.is_some() {
                self.savings += 1;
                return Ok(Flow::ExternalCall { next });
            }
        }
        Ok(Flow::Exit)
    }
    fn visit(&mut self, key: NodeKey) -> Result<Option<usize>, GuestPc> {
        if let Some(index) = self.indices.get(&key) {
            return Ok(Some(*index));
        }
        if self.instructions == MAX_INSTRUCTIONS {
            return Ok(None);
        }
        let words = self.snapshot(key.pc).ok_or(GuestPc(key.pc))?;
        let source = DecodedBlock::new(GuestPc(key.pc), words);
        let length = source.words().len();
        let exclusive = source.region.exclusive;
        let examined = source.words().to_vec();
        let instructions: Vec<_> = if exclusive {
            Vec::new()
        } else {
            (0..length)
                .map(|index| source.instruction(index).clone())
                .collect()
        };
        for (index, word) in examined.into_iter().enumerate() {
            self.considered.insert(key.pc + index as u64 * 4, word);
        }
        if exclusive || length == 0 || self.instructions + length > MAX_INSTRUCTIONS {
            return Ok(None);
        }
        let last = instructions.last().expect("非空节点").clone();
        for instruction in &instructions {
            self.used.insert(instruction.pc, instruction.word);
        }
        let index = self.nodes.len();
        self.indices.insert(key.clone(), index);
        self.instructions += instructions.len();
        self.nodes.push(Node {
            instructions,
            flow: Flow::Exit,
        });
        let next_pc = last.pc.wrapping_add(4);
        let flow = match last.action {
            // Calls need their own observed target evidence. A static loop
            // stays within the cyclic instruction region and exits before
            // either a direct or indirect guest call.
            Action::Branch(
                Branch::Direct { link: true, .. } | Branch::Indirect { link: true, .. },
            ) if self.goal == RegionGoal::Loop => Flow::Exit,

            Action::Branch(Branch::Direct { target, link: true })
                if self.can_inline(&key, target) =>
            {
                let mut calls = key.calls.clone();
                calls.push(Call {
                    callee: target,
                    continuation: next_pc,
                });
                let target = self.edge(target, calls)?;
                if target.node.is_some() {
                    self.savings += 1;
                    self.edge(next_pc, key.calls.clone())?;
                    Flow::Call { target }
                } else {
                    self.external_call(next_pc, key.calls.clone())?
                }
            }
            Action::Branch(Branch::Direct {
                target,
                link: false,
            }) => Flow::Next(self.edge(target, key.calls.clone())?),
            Action::Branch(Branch::Condition {
                target,
                condition: 14..=15,
            }) => Flow::Next(self.edge(target, key.calls.clone())?),
            Action::Branch(
                Branch::Condition { target, .. }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => {
                let next = self.edge(next_pc, key.calls.clone())?;
                let taken = self.edge(target, key.calls.clone())?;
                if next.node.is_some() || taken.node.is_some() {
                    self.savings += 1;
                }
                Flow::Conditional { taken, next }
            }
            Action::Branch(Branch::Indirect {
                reg,
                link: false,
                returning: true,
            }) if !key.calls.is_empty() => {
                let mut calls = key.calls.clone();
                let call = calls.pop().expect("内联上下文");
                let target = self.edge(call.continuation, calls)?;
                Flow::Guard {
                    target,
                    reg,
                    link: false,
                    clear_returns: false,
                }
            }
            Action::Branch(Branch::Indirect {
                reg,
                link: false,
                returning: true,
            }) if key.calls.is_empty() && self.return_target.is_some_and(|pc| pc.0 & 3 == 0) => {
                let target = self.edge(self.return_target.unwrap().0, Vec::new())?;
                if target.node.is_some() {
                    self.savings += 1;
                    Flow::Guard {
                        target,
                        reg,
                        link: false,
                        clear_returns: true,
                    }
                } else {
                    Flow::Exit
                }
            }
            Action::Branch(Branch::Indirect { reg, link, .. })
                if index == 0
                    && self.preferred.is_some_and(|pc| pc.0 & 3 == 0)
                    && (!link || self.can_inline(&key, self.preferred.expect("已核对目标").0)) =>
            {
                let target_pc = self.preferred.expect("已核对目标").0;
                let mut calls = key.calls.clone();
                if link {
                    calls.push(Call {
                        callee: target_pc,
                        continuation: next_pc,
                    });
                }
                let target = self.edge(target_pc, calls)?;
                if target.node.is_some() {
                    self.savings += 1;
                    if link {
                        self.edge(next_pc, key.calls.clone())?;
                    }
                    Flow::Guard {
                        target,
                        reg,
                        link,
                        clear_returns: false,
                    }
                } else if link {
                    self.external_call(next_pc, key.calls.clone())?
                } else {
                    Flow::Exit
                }
            }
            Action::Branch(
                Branch::Direct { link: true, .. } | Branch::Indirect { link: true, .. },
            ) => self.external_call(next_pc, key.calls.clone())?,
            action if !ends_block(&action) => Flow::Next(self.edge(next_pc, key.calls.clone())?),
            _ => Flow::Exit,
        };
        self.nodes[index].flow = flow;
        Ok(Some(index))
    }
    fn emit(
        &self,
        entry: EntryContract,
        geometry: Geometry,
        check_source: bool,
    ) -> Result<Emission, CompileError> {
        let all: Vec<_> = self
            .nodes
            .iter()
            .flat_map(|node| node.instructions.iter().cloned())
            .collect();
        let touches = all.iter().fold(RegSet::default(), |touches, instruction| {
            touches.union(instruction.touches)
        });
        let vector_dirty = all.iter().any(|instruction| instruction.vector);
        let aliases = Aliases::allocate(touches, &all)?;
        let mut compiler = Compiler {
            code: Encoder::new(),
            literals: Vec::new(),
            relocations: Vec::new(),
            recipes: Vec::new(),
            recovery_states: Vec::new(),
            recovery_index: HashMap::new(),
            exits: Vec::new(),
            entry,
            pin: entry.pin.map(|pin| pin.logical_base),
            aliases,
            pc: self.pc,
            geometry,
            region_end: 0,
            internal: BTreeMap::new(),
            back_targets: BTreeSet::new(),
            cold: Vec::new(),
            tier: CodeTier::Region,
        };
        let labels: Vec<_> = (0..self.nodes.len())
            .map(|_| compiler.code.label())
            .collect();
        let mut back_targets = BTreeSet::new();
        for (index, node) in self.nodes.iter().enumerate() {
            for edge in node.flow.edges().into_iter().flatten() {
                if let Some(target) = edge.node.filter(|target| *target <= index) {
                    back_targets.insert(target);
                }
            }
        }

        compiler.code.bti();
        let source_check_resume = if check_source {
            compiler.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
            compiler.requested(self.pc, entry.id);
            compiler.runtime(RuntimeSymbol::SourceCheck);
            let offset = compiler.code.offset() as u32;
            compiler.code.bti();
            Some(offset)
        } else {
            None
        };
        compiler.poll(self.pc, entry.id);
        let body_offset = compiler.code.offset() as u32;
        compiler.enter_aliases();
        let mut instruction_budget = self.instructions;
        for (index, node) in self.nodes.iter().enumerate() {
            let loop_next = match node.flow {
                Flow::Conditional { taken, next } if taken.node == Some(index) => Some(next),
                Flow::Next(edge) if edge.node == Some(index) => Some(edge),
                _ => None,
            };
            if !check_source
                && compiler.aliases.vectors.is_none()
                && let Some(next) = loop_next
                && is_self_loop(GuestPc(node.instructions[0].pc), &node.instructions)
            {
                instruction_budget +=
                    node.instructions.len() * (Compiler::loop_copies(&node.instructions) - 1);
                compiler.code.bind(labels[index]);
                compiler.pin = None;
                compiler.self_loop(&node.instructions, |compiler, _| {
                    // 第一份循环体退出时不能顺序落入第二份。内部后继
                    // 也明确跳转，继续复用区域别名，不走通用块出口。
                    compiler.hot_edge(next, &labels, usize::MAX);
                })?;
                compiler.pin = None;
                continue;
            }
            let checked_body =
                (check_source && back_targets.contains(&index)).then(|| compiler.code.label());
            if let Some(body) = checked_body {
                compiler.code.branch(body);
            }
            compiler.code.bind(labels[index]);
            // 所有前向路径总计不超过256条；仅循环回边重新轮询。
            if back_targets.contains(&index) {
                let pc = GuestPc(node.instructions[0].pc);
                if check_source {
                    compiler.aliases.leave(&mut compiler.code);
                    compiler.requested(pc, ContractId(0));
                    compiler.runtime(RuntimeSymbol::SourceCheck);
                } else {
                    compiler.region_poll(pc);
                }
            }
            if let Some(body) = checked_body {
                compiler.code.bind(body);
            }
            compiler.pin = None;
            let last_index = node.instructions.len() - 1;
            for (position, instruction) in node.instructions.iter().enumerate() {
                compiler
                    .aliases
                    .begin_instruction(&mut compiler.code, instruction)?;
                if position != last_index || matches!(node.flow, Flow::Exit) {
                    compiler.instruction(instruction)?;
                    if !ends_block(&instruction.action) {
                        compiler.aliases.finish_instruction(&mut compiler.code);
                    }
                    continue;
                }
                compiler.hot_flow(instruction, &node.flow, &labels, index + 1)?;
            }
        }
        compiler.cold_paths();
        compiler.pool();
        let additional_sources = self.ranges_after_primary(&self.used);
        let bytes: Vec<_> = self
            .primary
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        let emission = Emission {
            guest_pc: self.pc,
            tier: CodeTier::Region,
            preferred_target: self.preferred.or(self.return_target),
            source_bytes: bytes.len() as u32,
            source_hash: xxhash_rust::xxh3::xxh3_64(&bytes),
            source_words: self.primary.to_vec(),
            additional_sources,
            instruction_budget: instruction_budget as u32,
            code: compiler.code.finish()?,
            body_offset,
            source_check_resume,
            relocations: compiler.relocations,
            fault_recipes: compiler.recipes,
            recovery_states: compiler.recovery_states,
            exits: compiler.exits,
            entry,
            touches,
            vector_dirty,
            root_loop: self.closes_root_cycle(),
        };
        emission.validate().map_err(CompileError::Metadata)?;
        Ok(emission)
    }
}

impl Compiler {
    fn hot_edge(&mut self, edge: Edge, labels: &[Label], following: usize) {
        if let Some(node) = edge.node {
            if node != following {
                self.code.branch(labels[node]);
            }
        } else {
            self.direct(edge.pc);
        }
    }
    fn hot_flow(
        &mut self,
        instruction: &Decoded,
        flow: &Flow,
        labels: &[Label],
        following: usize,
    ) -> Result<(), CompileError> {
        match *flow {
            Flow::Exit => unreachable!("普通出口由已有发射器处理"),
            Flow::Next(edge) => {
                if !ends_block(&instruction.action) {
                    self.instruction(instruction)?;
                    self.aliases.finish_instruction(&mut self.code);
                } else {
                    self.aliases.finish_instruction(&mut self.code);
                }
                self.hot_edge(edge, labels, following);
            }
            Flow::Conditional { taken, next } => {
                let taken_label = taken
                    .node
                    .map(|node| labels[node])
                    .unwrap_or_else(|| self.code.label());
                let branch = match instruction.action {
                    Action::Branch(branch) => branch,
                    _ => unreachable!(),
                };
                let register = match branch {
                    Branch::Compare { reg, .. } | Branch::Test { reg, .. } => {
                        Some(self.aliases.reg(reg))
                    }
                    _ => None,
                };
                if let Some(reg) = register {
                    self.code.mov(Reg::X17, reg);
                }
                self.aliases.finish_instruction(&mut self.code);
                match branch {
                    Branch::Condition { condition, .. } => {
                        self.code.condition(condition, taken_label)
                    }
                    Branch::Compare { wide, nonzero, .. } => {
                        self.code.zero(Reg::X17, wide, nonzero, taken_label)
                    }
                    Branch::Test { bit, nonzero, .. } => {
                        self.code.bit(Reg::X17, bit, nonzero, taken_label)
                    }
                    _ => unreachable!(),
                }
                self.hot_edge(next, labels, following);
                if taken.node.is_none() {
                    self.cold.push(Cold::DirectExit {
                        label: taken_label,
                        aliases: self.aliases.clone(),
                        target: taken.pc,
                    });
                }
            }
            Flow::Call { target } => {
                self.guest_constant(self.aliases.reg(Reg::LR), instruction.pc.wrapping_add(4));
                self.aliases.finish_instruction(&mut self.code);
                self.hot_edge(target, labels, following);
            }
            Flow::ExternalCall { next } => {
                let Action::Branch(branch) = instruction.action else {
                    unreachable!()
                };
                self.branch(
                    instruction,
                    branch,
                    Some(labels[next.node.expect("区域内续点")]),
                );
            }
            Flow::Guard {
                target,
                reg,
                link,
                clear_returns,
            } => {
                let miss = self.code.label();
                let actual = self.aliases.reg(reg);
                if link {
                    // BLR X30 必须先固定原目标，再改写逻辑 LR。
                    self.code.mov(Reg::X17, actual);
                    self.code
                        .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
                }
                self.guest_constant(Reg::X16, target.pc.0);
                self.code
                    .xor(Reg::X16, Reg::X16, if link { Reg::X17 } else { actual });
                if link {
                    self.guest_constant(self.aliases.reg(Reg::LR), instruction.pc.wrapping_add(4));
                }
                self.aliases.finish_instruction(&mut self.code);
                self.code.zero(Reg::X16, true, true, miss);
                if clear_returns {
                    self.code
                        .store32(Reg::ZERO, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
                }
                self.hot_edge(target, labels, following);
                if clear_returns {
                    self.cold.push(Cold::DirectExit {
                        label: miss,
                        aliases: self.aliases.clone(),
                        target: GuestPc(instruction.pc),
                    });
                } else {
                    self.cold.push(Cold::RegionMiss {
                        label: miss,
                        aliases: self.aliases.clone(),
                        reg,
                        target_stored: link,
                    });
                }
            }
        }
        self.pin = None;
        Ok(())
    }
}
