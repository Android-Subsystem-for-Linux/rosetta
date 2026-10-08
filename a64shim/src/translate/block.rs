//! 基本块编译。访存只替换地址基址;写回、PC、SP 和传给 syscall 的值
//! 保持逻辑地址。编译阶段的寄存器计划与故障回译使用同一份映射。
#![forbid(unsafe_code)]

use super::*;
use crate::{
    abi::{GuestPc, engine as tlb},
    arena::table::Geometry,
    isa::{
        self, Action, Atomic, Branch, CacheOp, Decoded, Writeback,
        encode::{EncodeError, Encoder, Label},
        rename::{self, RenameError},
    },
};
use std::collections::{BTreeMap, BTreeSet};

const ANCHOR: Reg = match Reg::new(28) {
    Some(r) => r,
    None => panic!(),
};
const ENGINE_REGS: [Reg; 3] = [Reg::X16, Reg::X17, ANCHOR];

#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    #[error("代码块输入不完整")]
    Input,
    #[error("寄存器重命名: {0}")]
    Rename(#[from] RenameError),
    #[error("代码发射: {0}")]
    Encode(#[from] EncodeError),
    #[error("指令同时使用的寄存器超过当前分配形状")]
    Registers,
    #[error("编译元数据: {0}")]
    Metadata(&'static str),
}

/// 将有界的独占区间一起发射,避免条件分支的块尾落槽打断硬件
/// reservation。普通块仍在第一处控制边界结束。
struct SourceRegion {
    length: usize,
    reachable: BTreeSet<usize>,
    exclusive: bool,
    resolved: BTreeMap<usize, u64>,
    required_words: Option<usize>,
}
fn source_region(pc: GuestPc, words: &[u32]) -> SourceRegion {
    let first = words
        .iter()
        .enumerate()
        .position(|(index, word)| ends_block(&isa::decode(*word, pc.0 + index as u64 * 4).action))
        .map_or(words.len(), |index| index + 1);
    let ordinary = || SourceRegion {
        length: first,
        reachable: (0..first).collect(),
        exclusive: false,
        resolved: BTreeMap::new(),
        required_words: None,
    };
    let load = words[..first].iter().enumerate().position(|(index, word)| {
        matches!(
        isa::decode(*word,pc.0+index as u64*4).action,
        Action::Memory(memory) if memory.atomic==Atomic::LoadExclusive)
    });
    let Some(load) = load else { return ordinary() };
    let mut visited: BTreeSet<usize> = (0..load).collect();
    let mut initial = [None; 31];
    for (index, word) in words[..load].iter().enumerate() {
        initial = super::constants::transfer(initial, &isa::decode(*word, pc.0 + index as u64 * 4));
    }
    let mut pending = vec![(load, initial)];
    let mut facts: BTreeMap<usize, super::constants::Facts> = BTreeMap::new();
    let mut resolved = BTreeMap::new();
    let mut unresolved = BTreeSet::new();
    let mut found_store = false;
    let mut incomplete = false;
    let mut required_words = None;
    while let Some((index, incoming)) = pending.pop() {
        if index >= words.len() {
            incomplete = true;
            if let Some(required) = index.checked_add(1) {
                required_words =
                    Some(required_words.map_or(required, |old: usize| old.max(required)));
            }
            continue;
        }
        let input = if let Some(current) = facts.get_mut(&index) {
            if !super::constants::merge(current, incoming) {
                continue;
            }
            *current
        } else {
            facts.insert(index, incoming);
            incoming
        };
        visited.insert(index);
        let instruction = isa::decode(words[index], pc.0 + index as u64 * 4);
        let action = instruction.action;
        let output = super::constants::transfer(input, &instruction);
        let mut successor = |target: u64| {
            if let Some(delta) = target.checked_sub(pc.0) {
                if delta & 3 == 0 {
                    if let Ok(index) = usize::try_from(delta / 4) {
                        pending.push((index, output));
                    } else {
                        incomplete = true;
                    }
                }
            } else {
                incomplete = true;
            }
        };
        match action {
            Action::Memory(memory) if memory.atomic == Atomic::StoreExclusive => {
                found_store = true;
            }
            Action::Branch(Branch::Direct {
                target,
                link: false,
            }) => successor(target),
            Action::Branch(Branch::Condition {
                target,
                condition: 14..=15,
            }) => successor(target),
            Action::Branch(Branch::Indirect {
                reg, link: false, ..
            }) => {
                if let Some(known) = input
                    .get(reg.index() as usize)
                    .copied()
                    .flatten()
                    .filter(|known| known.relative)
                {
                    let target = known.value;
                    resolved.insert(index, target);
                    unresolved.remove(&index);
                    successor(target);
                } else {
                    resolved.remove(&index);
                    unresolved.insert(index);
                }
            }
            Action::Branch(
                Branch::Condition { target, .. }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => {
                successor(target);
                pending.push((index + 1, output));
            }
            Action::Branch(_)
            | Action::Syscall
            | Action::InstructionSync
            | Action::Reject(_)
            | Action::Cache {
                operation: CacheOp::Invalidate,
                ..
            } => {}
            _ => pending.push((index + 1, output)),
        }
    }
    if !found_store || !unresolved.is_empty() || incomplete {
        let mut region = ordinary();
        region.required_words = required_words;
        return region;
    }
    SourceRegion {
        length: visited.last().copied().unwrap_or(0) + 1,
        reachable: visited,
        exclusive: true,
        resolved,
        required_words: None,
    }
}

/// 形成有界可达区域,不把分支跳过的数据解释成指令。源码范围仍包括
/// 中间字节,因此磁盘键和失效依赖不会遗漏任何实际代码位置。
pub fn source_words(pc: GuestPc, words: &[u32]) -> usize {
    source_region(pc, words).length
}

/// 仅独占控制流请求更多源码。不能把当前缓冲区边界当成真实出口,
/// 尤其是一条条件路径已找到 STXR、另一条仍在下一页的情况。
pub fn required_source_words(pc: GuestPc, words: &[u32]) -> Option<usize> {
    source_region(pc, words).required_words
}

fn ends_block(action: &Action) -> bool {
    matches!(
        action,
        Action::Branch(_)
            | Action::Syscall
            | Action::InstructionSync
            | Action::Reject(_)
            | Action::Cache {
                operation: CacheOp::Invalidate,
                ..
            }
    )
}

/// 一个块只处理完整指令,遇到控制流/系统边界立即终止。输入由 runtime
/// 从实际映射读出,这里不读取客体内存,也不发射访存边界检查。
pub fn compile(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
) -> Result<Emission, CompileError> {
    compile_impl(pc, words, entry, geometry, false)
}
pub fn compile_checked(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
) -> Result<Emission, CompileError> {
    compile_impl(pc, words, entry, geometry, true)
}
fn compile_impl(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
    check_source: bool,
) -> Result<Emission, CompileError> {
    if words.is_empty() || pc.0 & 3 != 0 {
        return Err(CompileError::Input);
    }
    let mut instructions = Vec::new();
    let mut touches = RegSet::default();
    let mut vector_dirty = false;
    let region = source_region(pc, words);
    let length = region.length;
    let track_targets = !region.exclusive
        && matches!(
            isa::decode(words[length - 1], pc.0 + (length - 1) as u64 * 4).action,
            Action::Branch(Branch::Indirect {
                link: false,
                returning: false,
                ..
            })
        );
    let mut facts = [None; 31];
    for (index, word) in words[..length].iter().enumerate() {
        if !region.reachable.contains(&index) {
            continue;
        }
        let mut instruction = isa::decode(*word, pc.0 + index as u64 * 4);
        let known_target = if region.exclusive {
            region.resolved.get(&index).copied()
        } else if track_targets
            && let Action::Branch(Branch::Indirect {
                reg,
                link: false,
                returning: false,
            }) = instruction.action
        {
            facts
                .get(reg.index() as usize)
                .copied()
                .flatten()
                .filter(|known: &super::constants::Known| known.relative && known.value & 3 == 0)
                .map(|known| known.value)
        } else {
            None
        };
        if let Some(target) = known_target {
            instruction.action = Action::Branch(Branch::Direct {
                target,
                link: false,
            });
        }
        if track_targets {
            facts = super::constants::transfer(facts, &instruction);
        }
        touches = touches.union(instruction.touches);
        vector_dirty |= instruction.vector;
        instructions.push(instruction);
    }
    let aliases = Aliases::allocate(touches, &instructions)?;
    let fused = region.exclusive
        || instructions.iter().any(|instruction| {
            matches!(instruction.action, Action::Branch(_))
                && instruction.pc + 4 < pc.0 + length as u64 * 4
        });
    let mut compiler = Compiler {
        code: Encoder::new(),
        literals: Vec::new(),
        relocations: Vec::new(),
        recipes: Vec::new(),
        exits: Vec::new(),
        entry,
        pin: entry.pin.map(|pin| pin.logical_base),
        aliases,
        pc,
        geometry,
        region_end: pc.0 + length as u64 * 4,
        internal: BTreeMap::new(),
        back_targets: BTreeSet::new(),
    };
    if fused {
        for instruction in &instructions {
            let label = compiler.code.label();
            compiler.internal.insert(instruction.pc, label);
        }
        for instruction in &instructions {
            let target = match instruction.action {
                Action::Branch(
                    Branch::Direct {
                        target,
                        link: false,
                    }
                    | Branch::Condition { target, .. }
                    | Branch::Compare { target, .. }
                    | Branch::Test { target, .. },
                ) => target,
                _ => continue,
            };
            if target <= instruction.pc && compiler.internal.contains_key(&target) {
                compiler.back_targets.insert(target);
            }
        }
    }
    compiler.code.bti();
    let source_check_resume = if check_source {
        compiler.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
        compiler.requested(pc, entry.id);
        compiler.runtime(RuntimeSymbol::SourceCheck);
        let offset = compiler.code.offset() as u32;
        compiler.code.bti();
        Some(offset)
    } else {
        None
    };
    compiler.poll(pc);
    let body_offset = compiler.code.offset() as u32;
    compiler.aliases.enter(&mut compiler.code);
    let unrolled = !check_source && is_self_loop(pc, &instructions);
    if unrolled {
        compiler.self_loop(&instructions)?;
    } else {
        for instruction in &instructions {
            if let Some(label) = compiler.internal.get(&instruction.pc).copied() {
                let checked_backedge = (check_source
                    && compiler.back_targets.contains(&instruction.pc))
                .then(|| compiler.code.label());
                if let Some(body) = checked_backedge {
                    // 顺序进入已核对的块无需再退出；只有内部跳回走检查。
                    compiler.code.branch(body);
                }
                compiler.code.bind(label);
                if compiler.back_targets.contains(&instruction.pc) {
                    if check_source {
                        compiler.aliases.leave(&mut compiler.code);
                        compiler.requested(GuestPc(instruction.pc), ContractId(0));
                        compiler.runtime(RuntimeSymbol::SourceCheck);
                    } else {
                        compiler.region_poll(GuestPc(instruction.pc));
                    }
                }
                if let Some(body) = checked_backedge {
                    compiler.code.bind(body);
                }
                // 每个内部目标都可能有多个前驱,不借用线性扫描的钉状态。
                compiler.pin = None;
            }
            compiler
                .aliases
                .begin_instruction(&mut compiler.code, instruction)?;
            if matches!(
                instruction.action,
                Action::Branch(
                    Branch::Direct { link: false, .. }
                        | Branch::Condition { .. }
                        | Branch::Compare { .. }
                        | Branch::Test { .. }
                )
            ) && (region.exclusive || instruction.pc + 4 < compiler.region_end)
            {
                let mut branch = instruction.clone();
                if compiler.aliases.vectors.is_some() {
                    if let Action::Branch(Branch::Compare { reg, .. } | Branch::Test { reg, .. }) =
                        &mut branch.action
                    {
                        compiler.code.mov(Reg::X17, compiler.aliases.reg(*reg));
                        *reg = Reg::X17;
                    }
                    compiler.aliases.finish_instruction(&mut compiler.code);
                }
                compiler.region_branch(&branch)?;
            } else {
                compiler.instruction(instruction)?;
                if !ends_block(&instruction.action) {
                    compiler.aliases.finish_instruction(&mut compiler.code);
                }
                if region.exclusive
                    && matches!(instruction.action,Action::Memory(memory) if memory.atomic==Atomic::StoreExclusive)
                {
                    // 区域可能还有另一分支的终结点。成功/失败都从真正
                    // 的 STXR 下一条重新定位,不落入不相邻的发射标签。
                    compiler.direct(GuestPc(instruction.pc + 4));
                } else if region.exclusive
                    && !ends_block(&instruction.action)
                    && !region
                        .reachable
                        .contains(&(((instruction.pc + 4 - pc.0) / 4) as usize))
                {
                    compiler.direct(GuestPc(instruction.pc + 4));
                }
            }
        }
    }
    if !region.exclusive
        && !instructions.last().is_some_and(|i| {
            matches!(
                i.action,
                Action::Branch(_)
                    | Action::Syscall
                    | Action::InstructionSync
                    | Action::Reject(_)
                    | Action::Cache {
                        operation: CacheOp::Invalidate,
                        ..
                    }
            )
        })
    {
        compiler.direct(GuestPc(pc.0 + length as u64 * 4));
    }
    compiler.pool();
    let source: Vec<u8> = words[..length]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let emission = Emission {
        guest_pc: pc,
        source_bytes: source.len() as u32,
        instruction_budget: length as u32 * if unrolled { 2 } else { 1 },
        source_hash: xxhash_rust::xxh3::xxh3_64(&source),
        source_words: words[..length].to_vec(),
        code: compiler.code.finish()?,
        body_offset,
        source_check_resume,
        relocations: compiler.relocations,
        fault_recipes: compiler.recipes,
        exits: compiler.exits,
        entry,
        touches,
        vector_dirty,
    };
    emission.validate().map_err(CompileError::Metadata)?;
    Ok(emission)
}

fn loop_target(branch: Branch) -> Option<u64> {
    match branch {
        Branch::Direct {
            target,
            link: false,
        }
        | Branch::Condition { target, .. }
        | Branch::Compare { target, .. }
        | Branch::Test { target, .. } => Some(target),
        _ => None,
    }
}
fn is_self_loop(pc: GuestPc, instructions: &[Decoded]) -> bool {
    let Some(last) = instructions.last() else {
        return false;
    };
    if !matches!(last.action,Action::Branch(branch) if loop_target(branch)==Some(pc.0)) {
        return false;
    }
    instructions[..instructions.len()-1].iter().all(|instruction|
        !ends_block(&instruction.action) && !matches!(instruction.action,Action::Memory(memory) if matches!(memory.atomic,Atomic::LoadExclusive|Atomic::StoreExclusive)))
}

/// 对块里出现的引擎寄存器一次性重命名。被替代的普通寄存器在块首落
/// 私有槽,块尾恢复;没有用到引擎寄存器的块不产生保存/恢复指令。
#[derive(Clone)]
struct Aliases {
    writes: RegSet,
    map: [Reg; 32],
    pairs: Vec<(Reg, Reg)>,
    tls: Option<Reg>,
    vectors: Option<[u8; 4]>,
    window: Option<ValueLocation>,
}

impl Aliases {
    fn allocate(touches: RegSet, instructions: &[Decoded]) -> Result<Self, CompileError> {
        match Self::allocate_gpr(touches, instructions, true) {
            Ok(aliases) => Ok(aliases),
            Err(CompileError::Registers) => Self::allocate_vectors(instructions),
            Err(error) => Err(error),
        }
    }
    fn allocate_gpr(
        touches: RegSet,
        instructions: &[Decoded],
        cache_exclusive: bool,
    ) -> Result<Self, CompileError> {
        let mut map = rename::identity();
        let mut pairs = Vec::new();
        let mut available: Vec<Reg> = (0..31)
            .filter_map(Reg::new)
            .filter(|r| !touches.contains(*r) && !ENGINE_REGS.contains(r) && r.index() != 18)
            .collect();
        // CASP 的寄存器对必须作为一组分配,不能把两个元素拆开。
        let mut paired = Vec::new();
        for i in instructions {
            if let Some(instruction) = &i.instruction {
                for operand in instruction.operands {
                    if let yaxpeax_arm::armv8::a64::Operand::RegisterPair(_, n) = operand
                        && n < 30
                        && (ENGINE_REGS
                            .iter()
                            .any(|r| r.index() == n as u8 || r.index() == n as u8 + 1))
                        && !paired.contains(&(n as u8))
                    {
                        paired.push(n as u8);
                    }
                }
            }
        }
        for first in paired {
            let position = available
                .iter()
                .position(|r| {
                    r.index() & 1 == 0
                        && available.contains(&Reg::new(r.index() + 1).expect("连续对"))
                })
                .ok_or(CompileError::Registers)?;
            let a = available.remove(position);
            let b = Reg::new(a.index() + 1).expect("连续对");
            available.retain(|r| *r != b);
            for (guest, native) in [
                (Reg::new(first).expect("CASP 首寄存器"), a),
                (Reg::new(first + 1).expect("CASP 次寄存器"), b),
            ] {
                map[guest.index() as usize] = native;
                pairs.push((guest, native));
            }
        }
        for guest in ENGINE_REGS {
            if touches.contains(guest) && map[guest.index() as usize] == guest {
                let native = available.pop().ok_or(CompileError::Registers)?;
                map[guest.index() as usize] = native;
                pairs.push((guest, native));
            }
        }
        let exclusive = cache_exclusive && instructions.iter().any(|instruction|
            matches!(instruction.action, Action::Memory(memory) if memory.atomic == Atomic::LoadExclusive));
        let needs_tls = exclusive
            && instructions.iter().any(|instruction| {
                matches!(
                    instruction.action,
                    Action::TpidrRead(_) | Action::TpidrWrite(_)
                )
            });
        let tls = if needs_tls {
            Some(available.pop().ok_or(CompileError::Registers)?)
        } else {
            None
        };
        let chase = cache_exclusive
            && instructions.first().is_some_and(|first| {
                is_self_loop(GuestPc(first.pc), instructions)
                    && instructions.iter().any(Decoded::is_pointer_chase)
            });
        let window = if exclusive || chase {
            Some(ValueLocation::Hardware(
                available.pop().ok_or(CompileError::Registers)?,
            ))
        } else {
            None
        };
        Ok(Self {
            writes: instructions
                .iter()
                .fold(RegSet::default(), |writes, instruction| {
                    writes.union(instruction.writes)
                }),
            map,
            pairs,
            tls,
            vectors: None,
            window,
        })
    }
    fn allocate_vectors(instructions: &[Decoded]) -> Result<Self, CompileError> {
        use yaxpeax_arm::armv8::a64::Operand;
        let mut used = [false; 32];
        for instruction in instructions {
            if let Some(raw) = &instruction.instruction {
                for operand in raw.operands {
                    let group = match operand {
                        Operand::SIMDRegister(_, n)
                        | Operand::SIMDRegisterElements(_, n, _)
                        | Operand::SIMDRegisterElementsLane(_, n, _, _)
                        | Operand::SIMDRegisterElementsMultipleLane(_, n, _, _, _) => Some((n, 1)),
                        Operand::SIMDRegisterGroup(_, n, _, count)
                        | Operand::SIMDRegisterGroupLane(n, _, count, _) => Some((n, count)),
                        _ => None,
                    };
                    if let Some((first, count)) = group {
                        for index in 0..count {
                            used[(first as usize + index as usize) & 31] = true;
                        }
                    }
                }
            }
        }
        let available: Vec<u8> = (0..32u8)
            .rev()
            .filter(|reg| !used[*reg as usize])
            .take(4)
            .collect();
        let vectors: [u8; 4] = available.try_into().map_err(|_| CompileError::Registers)?;
        Ok(Self {
            writes: instructions.iter().fold(RegSet::default(), |writes, instruction| {
                writes.union(instruction.writes)
            }),
            map: rename::identity(),
            pairs: Vec::new(),
            tls: None,
            vectors: Some(vectors),
            window: instructions.iter().any(|instruction|
                matches!(instruction.action, Action::Memory(memory) if memory.atomic == Atomic::LoadExclusive))
                .then_some(ValueLocation::VectorLane { vector: vectors[3], lane: 1 }),
        })
    }
    fn begin_instruction(
        &mut self,
        code: &mut Encoder,
        instruction: &Decoded,
    ) -> Result<(), CompileError> {
        let Some(vectors) = self.vectors else {
            return Ok(());
        };
        let local = Self::allocate_gpr(
            instruction.touches,
            core::slice::from_ref(instruction),
            false,
        )?;
        self.map = local.map;
        self.pairs = local.pairs;
        if self.pairs.len() > 4 {
            return Err(CompileError::Registers);
        }
        // 四对 CASP 别名需要占用全部 upper lane。先把 B 暂存于专用
        // x17,访存使用它,恢复受借 GPR 后再把 B 放回第四个 upper lane。
        if self.window.is_some() && self.pairs.len() == 4 {
            code.vector_to_gpr(Reg::X17, vectors[3], 1);
        }
        for (index, (guest, native)) in self.pairs.iter().enumerate() {
            code.vector_from_gpr(vectors[index], 1, *native);
            if let Some(role) = ENGINE_REGS.iter().position(|reg| reg == guest) {
                code.vector_to_gpr(*native, vectors[role], 0);
            } else {
                code.mov(*native, *guest);
            }
        }
        Ok(())
    }
    fn finish_values(&self, code: &mut Encoder) {
        let Some(vectors) = self.vectors else {
            return;
        };
        for (guest, native) in &self.pairs {
            if let Some(role) = ENGINE_REGS.iter().position(|reg| reg == guest) {
                code.vector_from_gpr(vectors[role], 0, *native);
            } else {
                code.mov(*guest, *native);
            }
        }
        for (index, (_, native)) in self.pairs.iter().enumerate() {
            code.vector_to_gpr(*native, vectors[index], 1);
        }
    }
    fn finish_instruction(&mut self, code: &mut Encoder) {
        if self.vectors.is_none() {
            return;
        }
        self.finish_values(code);
        if self.window.is_some() && self.pairs.len() == 4 {
            code.vector_from_gpr(self.vectors.unwrap()[3], 1, Reg::X17);
        }
        self.map = rename::identity();
        self.pairs.clear();
    }
    fn vector_spills(&self) -> Vec<(u8, u32)> {
        self.vectors.map_or_else(Vec::new, |vectors| {
            vectors
                .iter()
                .enumerate()
                .map(|(index, reg)| (*reg, tlb::VECTOR_SPILLS + index as u32 * 16))
                .collect()
        })
    }
    fn enter(&self, code: &mut Encoder) {
        if let Some(vectors) = self.vectors {
            for (index, vector) in vectors.iter().copied().enumerate() {
                code.store_vector(vector, ANCHOR, tlb::VECTOR_SPILLS + index as u32 * 16);
                let offset = if index < 3 {
                    tlb::home(ENGINE_REGS[index].index())
                } else {
                    crate::abi::TPIDR_OFFSET as u32
                };
                code.load64(Reg::X17, Base::Gpr(ANCHOR), offset);
                code.vector_from_gpr(vector, 0, Reg::X17);
            }
            if self.window.is_some() {
                code.load64(Reg::X17, Base::Gpr(ANCHOR), tlb::WINDOW_BASE);
                code.vector_from_gpr(vectors[3], 1, Reg::X17);
            }
            return;
        }
        for (guest, native) in &self.pairs {
            code.store64(*native, Base::Gpr(ANCHOR), tlb::spill(native.index()));
            if ENGINE_REGS.contains(guest) {
                code.load64(*native, Base::Gpr(ANCHOR), tlb::home(guest.index()));
            } else {
                code.mov(*native, *guest);
            }
        }
        if let Some(reg) = self.tls {
            code.store64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
            code.load64(reg, Base::Gpr(ANCHOR), crate::abi::TPIDR_OFFSET as u32);
        }
        if let Some(ValueLocation::Hardware(reg)) = self.window {
            code.store64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
            code.load64(reg, Base::Gpr(ANCHOR), tlb::WINDOW_BASE);
        }
    }
    fn leave(&self, code: &mut Encoder) {
        if let Some(vectors) = self.vectors {
            self.finish_values(code);
            for (index, vector) in vectors.iter().copied().enumerate() {
                code.vector_to_gpr(Reg::X17, vector, 0);
                let offset = if index < 3 {
                    tlb::home(ENGINE_REGS[index].index())
                } else {
                    crate::abi::TPIDR_OFFSET as u32
                };
                if index == 3 || self.writes.contains(ENGINE_REGS[index]) {
                    code.store64(Reg::X17, Base::Gpr(ANCHOR), offset);
                }
                code.load_vector(vector, ANCHOR, tlb::VECTOR_SPILLS + index as u32 * 16);
            }
            return;
        }
        if let Some(reg) = self.tls {
            code.store64(reg, Base::Gpr(ANCHOR), crate::abi::TPIDR_OFFSET as u32);
            code.load64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
        }
        for (guest, native) in &self.pairs {
            if ENGINE_REGS.contains(guest) {
                if self.writes.contains(*guest) {
                    code.store64(*native, Base::Gpr(ANCHOR), tlb::home(guest.index()));
                }
            } else {
                code.mov(*guest, *native);
            }
        }
        for (_, native) in &self.pairs {
            code.load64(*native, Base::Gpr(ANCHOR), tlb::spill(native.index()));
        }
        if let Some(ValueLocation::Hardware(reg)) = self.window {
            code.load64(reg, Base::Gpr(ANCHOR), tlb::spill(reg.index()));
        }
    }
    fn locations(&self) -> [ValueLocation; 31] {
        let mut locations = core::array::from_fn(|n| {
            ValueLocation::Hardware(Reg::new(n as u8).expect("现场寄存器"))
        });
        for (index, guest) in ENGINE_REGS.iter().copied().enumerate() {
            locations[guest.index() as usize] =
                self.vectors
                    .map_or(ValueLocation::Image(tlb::home(guest.index())), |vectors| {
                        ValueLocation::VectorLane {
                            vector: vectors[index],
                            lane: 0,
                        }
                    });
        }
        for (index, (guest, native)) in self.pairs.iter().enumerate() {
            locations[guest.index() as usize] = ValueLocation::Hardware(*native);
            locations[native.index() as usize] = self.vectors.map_or(
                ValueLocation::Image(tlb::spill(native.index())),
                |vectors| ValueLocation::VectorLane {
                    vector: vectors[index],
                    lane: 1,
                },
            );
        }
        if let Some(reg) = self.tls {
            locations[reg.index() as usize] = ValueLocation::Image(tlb::spill(reg.index()));
        }
        if let Some(ValueLocation::Hardware(reg)) = self.window {
            locations[reg.index() as usize] = ValueLocation::Image(tlb::spill(reg.index()));
        }
        locations
    }
    fn tls_location(&self) -> ValueLocation {
        if let Some(vectors) = self.vectors {
            return ValueLocation::VectorLane {
                vector: vectors[3],
                lane: 0,
            };
        }
        self.tls.map_or(
            ValueLocation::Image(crate::abi::TPIDR_OFFSET as u32),
            ValueLocation::Hardware,
        )
    }
    fn reg(&self, guest: Reg) -> Reg {
        self.map[guest.index() as usize]
    }
    fn load_window(&self, code: &mut Encoder, destination: Reg) {
        match self.window {
            Some(ValueLocation::Hardware(reg)) => code.mov(destination, reg),
            Some(ValueLocation::VectorLane { vector, lane }) => {
                if self.pairs.len() == 4 {
                    if destination != Reg::X17 {
                        code.mov(destination, Reg::X17);
                    }
                } else {
                    code.vector_to_gpr(destination, vector, lane);
                }
            }
            None => code.load64(destination, Base::Gpr(ANCHOR), tlb::WINDOW_BASE),
            _ => unreachable!("window 只缓存于寄存器"),
        }
    }
}

struct Compiler {
    code: Encoder,
    literals: Vec<(Label, RelocationKind)>,
    relocations: Vec<Relocation>,
    recipes: Vec<FaultRecipe>,
    exits: Vec<Exit>,
    entry: EntryContract,
    pin: Option<Base>,
    aliases: Aliases,
    pc: GuestPc,
    geometry: Geometry,
    region_end: u64,
    internal: BTreeMap<u64, Label>,
    back_targets: BTreeSet<u64>,
}

impl Compiler {
    fn loop_end_pin(
        &self,
        instructions: &[Decoded],
        pin: Option<Base>,
    ) -> Result<(Option<Base>, usize), CompileError> {
        // 用真正的发射规则求循环出口状态;不另维护一份 clobber/写回规则。
        let mut trial = Self {
            code: Encoder::new(),
            literals: Vec::new(),
            relocations: Vec::new(),
            recipes: Vec::new(),
            exits: Vec::new(),
            entry: self.entry,
            pin,
            aliases: self.aliases.clone(),
            pc: self.pc,
            geometry: self.geometry,
            region_end: self.region_end,
            internal: BTreeMap::new(),
            back_targets: BTreeSet::new(),
        };
        for instruction in &instructions[..instructions.len() - 1] {
            trial
                .aliases
                .begin_instruction(&mut trial.code, instruction)?;
            trial.instruction(instruction)?;
            trial.aliases.finish_instruction(&mut trial.code);
        }
        Ok((trial.pin, trial.code.offset()))
    }
    /// 两次逻辑迭代共用一次区域寄存器准备。每次条件判断仍发生在
    /// 原 PC,任意一次可正常退出;每两次迭代轮询一次,不省略中断。
    fn self_loop(&mut self, instructions: &[Decoded]) -> Result<(), CompileError> {
        let last = instructions.last().ok_or(CompileError::Input)?;
        let seed = if self.aliases.vectors.is_none() && instructions.iter().any(|instruction|
            matches!(instruction.action, Action::Memory(memory) if matches!(memory.base, Base::Gpr(_)))) {
            let (candidate, ordinary_bytes) = self.loop_end_pin(instructions, None)?;
            if let Some(base) = candidate {
                let (end, seeded_bytes) = self.loop_end_pin(instructions, Some(base))?;
                (end == Some(base) && seeded_bytes < ordinary_bytes).then_some(base)
            } else { None }
        } else { None };
        if let Some(base) = seed {
            self.pin(base);
        } else {
            self.pin = None;
        }
        let head = self.code.label();
        self.code.bind(head);
        self.region_poll(self.pc);
        for iteration in 0..2 {
            for instruction in &instructions[..instructions.len() - 1] {
                self.aliases
                    .begin_instruction(&mut self.code, instruction)?;
                self.instruction(instruction)?;
                self.aliases.finish_instruction(&mut self.code);
            }
            self.aliases.begin_instruction(&mut self.code, last)?;
            let mut branch = match last.action {
                Action::Branch(branch) => branch,
                _ => return Err(CompileError::Input),
            };
            if self.aliases.vectors.is_some() {
                if let Branch::Compare { reg, .. } | Branch::Test { reg, .. } = &mut branch {
                    self.code.mov(Reg::X17, self.aliases.reg(*reg));
                    *reg = Reg::X17;
                }
                self.aliases.finish_instruction(&mut self.code);
            }
            let taken = if iteration == 0 {
                self.code.label()
            } else {
                head
            };
            let unconditional = matches!(
                branch,
                Branch::Direct { link: false, .. }
                    | Branch::Condition {
                        condition: 14..=15,
                        ..
                    }
            );
            match branch {
                Branch::Direct { link: false, .. }
                | Branch::Condition {
                    condition: 14..=15, ..
                } => self.code.branch(taken),
                Branch::Condition { condition, .. } => self.code.condition(condition, taken),
                Branch::Compare {
                    reg, wide, nonzero, ..
                } => self.code.zero(self.aliases.reg(reg), wide, nonzero, taken),
                Branch::Test {
                    reg, bit, nonzero, ..
                } => self.code.bit(self.aliases.reg(reg), bit, nonzero, taken),
                _ => return Err(CompileError::Input),
            }
            if !unconditional {
                self.direct(GuestPc(last.pc + 4));
            }
            if iteration == 0 {
                self.code.bind(taken);
            }
            // 第一轮的退出代码只在 false 路径执行。true 路径继续
            // 使用同一份别名分配;其静态 pin 仍由第一轮体决定。
        }
        debug_assert!(
            seed.is_none() || self.pin == seed,
            "循环出口地址钉与入口不一致"
        );
        Ok(())
    }
    fn region_branch(&mut self, instruction: &Decoded) -> Result<(), CompileError> {
        // 成功的 fallthrough 路径不离开别名分配,因此没有辅助 store。
        // taken 出口才归还别名和钉契约;其后由正常派发处理。
        let target = match instruction.action {
            Action::Branch(
                Branch::Direct {
                    target,
                    link: false,
                }
                | Branch::Condition { target, .. }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => target,
            _ => return Err(CompileError::Input),
        };
        if let Some(label) = self.internal.get(&target).copied() {
            match instruction.action {
                Action::Branch(Branch::Direct { link: false, .. }) => self.code.branch(label),
                Action::Branch(Branch::Condition { condition, .. }) => {
                    self.code.condition(condition, label)
                }
                Action::Branch(Branch::Compare {
                    reg, nonzero, wide, ..
                }) => self.code.zero(self.aliases.reg(reg), wide, nonzero, label),
                Action::Branch(Branch::Test {
                    reg, bit, nonzero, ..
                }) => self.code.bit(self.aliases.reg(reg), bit, nonzero, label),
                _ => return Err(CompileError::Input),
            };
            return Ok(());
        }
        if matches!(
            instruction.action,
            Action::Branch(Branch::Direct { link: false, .. })
        ) {
            self.direct(GuestPc(target));
            return Ok(());
        }
        if matches!(
            instruction.action,
            Action::Branch(Branch::Condition {
                condition: 14..=15,
                ..
            })
        ) {
            self.direct(GuestPc(target));
            return Ok(());
        }
        let continuation = self.code.label();
        let target = match instruction.action {
            Action::Branch(Branch::Condition { target, condition }) => {
                self.code.condition(condition ^ 1, continuation);
                target
            }
            Action::Branch(Branch::Compare {
                target,
                reg,
                nonzero,
                wide,
            }) => {
                self.code
                    .zero(self.aliases.reg(reg), wide, !nonzero, continuation);
                target
            }
            Action::Branch(Branch::Test {
                target,
                reg,
                bit,
                nonzero,
            }) => {
                self.code
                    .bit(self.aliases.reg(reg), bit, !nonzero, continuation);
                target
            }
            _ => return Err(CompileError::Input),
        };
        self.direct(GuestPc(target));
        self.code.bind(continuation);
        Ok(())
    }
    fn region_poll(&mut self, pc: GuestPc) {
        let body = self.code.label();
        self.code.load32(Reg::X17, Base::Gpr(ANCHOR), tlb::PENDING);
        self.code.zero(Reg::X17, false, false, body);
        // 只在实际暂停/中断时归还别名。正常独占序列不产生辅助 store。
        self.aliases.leave(&mut self.code);
        self.requested(pc, ContractId(0));
        self.runtime(RuntimeSymbol::Safepoint);
        self.code.bind(body);
    }
    fn literal(&mut self, reg: Reg, kind: RelocationKind) {
        let label = self.code.label();
        self.code.literal(reg, label);
        self.literals.push((label, kind));
    }
    fn guest_constant(&mut self, reg: Reg, value: u64) {
        self.literal(
            reg,
            RelocationKind::Const(Constant::GuestRelative(value.wrapping_sub(self.pc.0) as i64)),
        );
    }
    fn runtime(&mut self, symbol: RuntimeSymbol) {
        self.literal(Reg::X16, RelocationKind::Const(Constant::Runtime(symbol)));
        self.code.branch_register(Reg::X16);
    }
    fn requested(&mut self, pc: GuestPc, contract: ContractId) {
        self.guest_constant(Reg::X17, pc.0);
        self.code
            .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        self.code.small(Reg::X17, contract.0);
        self.code
            .store32(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTRACT);
    }
    fn poll(&mut self, pc: GuestPc) {
        let body = self.code.label();
        self.code.load32(Reg::X17, Base::Gpr(ANCHOR), tlb::PENDING);
        self.code.zero(Reg::X17, false, false, body);
        self.requested(pc, self.entry.id);
        self.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
        self.runtime(RuntimeSymbol::Safepoint);
        self.code.bind(body);
    }
    fn memory_site(&mut self, instruction: &Decoded, start: usize, write: bool) {
        self.recipes.push(FaultRecipe {
            start: start as u32,
            end: self.code.offset() as u32,
            guest_pc: GuestPc(instruction.pc),
            registers: self.aliases.locations(),
            sp: ValueLocation::MappedSp,
            tpidr: self.aliases.tls_location(),
            write,
            instruction_fetch: false,
            fetch_target: None,
            vector_spills: self.aliases.vector_spills(),
        });
    }
    fn base(&self, base: Base) -> Base {
        match base {
            Base::Gpr(reg) => Base::Gpr(self.aliases.reg(reg)),
            Base::Sp => Base::Sp,
        }
    }
    fn pin(&mut self, base: Base) {
        if self.pin == Some(base) {
            return;
        }
        self.aliases.load_window(&mut self.code, Reg::X17);
        match self.base(base) {
            Base::Gpr(reg) => self.code.add(Reg::X16, reg, Reg::X17),
            Base::Sp => {
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.code.add(Reg::X16, Reg::X16, Reg::X17);
            }
        }
        self.pin = Some(base);
    }
    fn instruction(&mut self, instruction: &Decoded) -> Result<(), CompileError> {
        match instruction.action {
            Action::Memory(memory) => {
                let indexed = instruction.is_pointer_chase()
                    && matches!(self.aliases.window, Some(ValueLocation::Hardware(_)));
                let start = if indexed {
                    let Some(ValueLocation::Hardware(window)) = self.aliases.window else {
                        unreachable!()
                    };
                    let Base::Gpr(base) = memory.base else {
                        unreachable!()
                    };
                    let start = self.code.offset();
                    let base = self.aliases.reg(base);
                    self.code.load64_indexed(base, window, base);
                    start
                } else {
                    if memory.base != Base::Sp {
                        self.pin(memory.base);
                    }
                    // 原指令保留 native 基址的写回，SP 保留硬件对齐语义。
                    let word = rename::rename(instruction.word, &self.aliases.map)?;
                    let word = if memory.base == Base::Sp {
                        word
                    } else {
                        (word & !(31 << 5)) | (Reg::X16.bits() << 5)
                    };
                    let start = self.code.offset();
                    self.code.raw(word);
                    start
                };
                self.memory_site(instruction, start, memory.write);
                if memory.writeback != Writeback::None
                    && let Base::Gpr(base) = memory.base
                {
                    // 硬件在异常入口留下什么写回值,就还原什么值;
                    // 不假定所有 CPU 的中止都发生在写回之前。
                    self.recipes.last_mut().expect("访存现场").registers[base.index() as usize] =
                        ValueLocation::Mapped(Reg::X16);
                }
                match if memory.base == Base::Sp {
                    Writeback::None
                } else {
                    memory.writeback
                } {
                    Writeback::None => {}
                    Writeback::Pre(delta) | Writeback::Post(delta) => {
                        self.adjust(self.base(memory.base), delta)
                    }
                    Writeback::PostRegister(reg) => {
                        let rn = self.base(memory.base);
                        match rn {
                            Base::Gpr(base) => self.code.add(base, base, self.aliases.reg(reg)),
                            Base::Sp => {
                                self.code.add_immediate(Base::Gpr(Reg::X17), Base::Sp, 0);
                                self.code.add(Reg::X17, Reg::X17, self.aliases.reg(reg));
                                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X17), 0);
                            }
                        }
                    }
                }
                if memory.base == Base::Sp
                    && memory.writeback != Writeback::None
                    && self.pin == Some(Base::Sp)
                {
                    self.pin = None;
                }
                // SP 寻址不会重新建立 x16。它写入继承钉的逻辑寄存器时,
                // 旧 native 地址必须撤销;不能只检查当前访存的 Rn。
                if self.pin.is_some_and(|base| matches!(base, Base::Gpr(reg)
                    if memory.data_regs.contains(reg) && (!memory.write
                        || matches!(memory.atomic, Atomic::ReadModifyWrite | Atomic::StoreExclusive)))) {
                    self.pin = None;
                }
            }
            Action::Literal {
                address,
                rt,
                bytes,
                vector,
                signed,
            } => {
                self.literal(
                    Reg::X16,
                    RelocationKind::MapAddress(address.wrapping_sub(self.pc.0) as i64),
                );
                let opcode = if vector {
                    match bytes {
                        4 => 0xbd400000,
                        8 => 0xfd400000,
                        16 => 0x3dc00000,
                        _ => return Err(CompileError::Input),
                    }
                } else if signed {
                    0xb9800000
                } else if bytes == 8 {
                    0xf9400000
                } else {
                    0xb9400000
                };
                let target = if vector { rt } else { self.aliases.reg(rt) };
                let start = self.code.offset();
                self.code
                    .raw(opcode | (Reg::X16.bits() << 5) | target.bits());
                self.memory_site(instruction, start, false);
                self.pin = None;
            }
            Action::PcRelative { value, rd } => {
                self.guest_constant(self.aliases.reg(rd), value);
                self.clobber(instruction);
            }
            Action::TpidrRead(reg) => {
                if let Some(vectors) = self.aliases.vectors {
                    self.code
                        .vector_to_gpr(self.aliases.reg(reg), vectors[3], 0);
                } else if let Some(tls) = self.aliases.tls {
                    self.code.mov(self.aliases.reg(reg), tls);
                } else {
                    self.code.load64(
                        self.aliases.reg(reg),
                        Base::Gpr(ANCHOR),
                        crate::abi::TPIDR_OFFSET as u32,
                    );
                }
                self.clobber(instruction);
            }
            Action::TpidrReadOnly(reg) => {
                self.code.mov(self.aliases.reg(reg), Reg::ZERO);
                self.clobber(instruction);
            }
            Action::TpidrWrite(reg) => {
                if let Some(vectors) = self.aliases.vectors {
                    self.code
                        .vector_from_gpr(vectors[3], 0, self.aliases.reg(reg));
                } else if let Some(tls) = self.aliases.tls {
                    self.code.mov(tls, self.aliases.reg(reg));
                } else {
                    self.code.store64(
                        self.aliases.reg(reg),
                        Base::Gpr(ANCHOR),
                        crate::abi::TPIDR_OFFSET as u32,
                    );
                }
            }
            Action::InvertCarry => {
                let start = self.code.offset();
                self.code.raw(instruction.word);
                self.memory_site(instruction, start, false);
            }
            Action::StackArithmetic | Action::ImplicitStack => {
                // 最常见的 64 位 SP→SP 加减只改变 G 的位移,原生执行
                // 已保持 B+G;不能把这项优化应用到会产生 NZCV 的指令。
                let immediate = instruction.word & 0x1f000000 == 0x11000000;
                let extended = instruction.word & 0x1f200000 == 0x0b200000;
                if instruction.word >> 31 != 0
                    && instruction.word & (1 << 29) == 0
                    && (immediate || extended)
                    && instruction.word & 31 == 31
                    && (instruction.word >> 5) & 31 == 31
                {
                    let start = self.code.offset();
                    self.code
                        .raw(rename::rename(instruction.word, &self.aliases.map)?);
                    self.memory_site(instruction, start, false);
                    self.pin = None;
                    return Ok(());
                }
                // mov Xd,SP(ADD #0)直接得到 G,不用临时改写硬件 SP。
                if instruction.word & 0xffffffe0 == 0x910003e0 && instruction.word & 31 != 31 {
                    self.aliases.load_window(&mut self.code, Reg::X17);
                    self.code.sub_sp(
                        self.aliases
                            .reg(Reg::new((instruction.word & 31) as u8).expect("目的寄存器")),
                        Reg::X17,
                    );
                    self.clobber(instruction);
                    return Ok(());
                }
                // 仅在 guest 显式读取/运算 SP 时暂时还原 G。访存不经过
                // 这段,从而 SP 密集代码仍使用原生寻址和对齐检查。
                self.aliases.load_window(&mut self.code, Reg::X17);
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.code.sub(Reg::X16, Reg::X16, Reg::X17);
                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X16), 0);
                let word = rename::rename(instruction.word, &self.aliases.map)?;
                let start = self.code.offset();
                self.code.raw(word);
                self.memory_site(instruction, start, false);
                self.recipes.last_mut().expect("刚生成的现场").sp = ValueLocation::HardwareSp;
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.aliases.load_window(&mut self.code, Reg::X17);
                self.code.add(Reg::X16, Reg::X16, Reg::X17);
                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X16), 0);
                self.pin = None;
            }
            Action::Verbatim => {
                let word = rename::rename(instruction.word, &self.aliases.map)?;
                let start = self.code.offset();
                self.code.raw(word);
                self.memory_site(instruction, start, false);
                if !self.mirror_immediate(instruction) {
                    self.clobber(instruction);
                }
            }
            Action::Hint => {}
            Action::Syscall => self.boundary(
                GuestPc(instruction.pc + 4),
                RuntimeSymbol::Syscall,
                ExitTarget::Syscall(GuestPc(instruction.pc + 4)),
            ),
            Action::InstructionSync => {
                let start = self.code.offset();
                self.code.raw(instruction.word);
                self.memory_site(instruction, start, false);
                // 下一条指令及其同页直连目标须重新选择本地入口。
                self.boundary(
                    GuestPc(instruction.pc + 4),
                    RuntimeSymbol::InstructionSync,
                    ExitTarget::Direct(GuestPc(instruction.pc + 4)),
                );
            }
            Action::Reject(_) => self.boundary(
                GuestPc(instruction.pc),
                RuntimeSymbol::FaultReenter,
                ExitTarget::Fault(GuestPc(instruction.pc)),
            ),
            Action::Branch(branch) => self.branch(instruction, branch),
            Action::Cache { reg, operation } => match operation {
                CacheOp::Clean | CacheOp::Zero => {
                    self.aliases.load_window(&mut self.code, Reg::X16);
                    self.code.add(Reg::X16, self.aliases.reg(reg), Reg::X16);
                    let start = self.code.offset();
                    self.code.raw((instruction.word & !31) | Reg::X16.bits());
                    self.memory_site(instruction, start, operation == CacheOp::Zero);
                    self.pin = None;
                }
                CacheOp::Invalidate => {
                    self.code.mov(Reg::X17, self.aliases.reg(reg));
                    self.code.store64(Reg::X17, Base::Gpr(ANCHOR), tlb::PIN);
                    // 原生 IC 保留地址翻译/权限异常,然后另行撤销 DBT
                    // 缓存;仅通知失效会把无映射地址的异常吞掉。
                    self.aliases.load_window(&mut self.code, Reg::X16);
                    self.code.add(Reg::X16, self.aliases.reg(reg), Reg::X16);
                    let start = self.code.offset();
                    self.code.raw((instruction.word & !31) | Reg::X16.bits());
                    self.memory_site(instruction, start, false);
                    self.pin = None;
                    self.boundary(
                        GuestPc(instruction.pc + 4),
                        RuntimeSymbol::CacheInvalidate,
                        ExitTarget::Direct(GuestPc(instruction.pc + 4)),
                    );
                }
            },
        }
        Ok(())
    }
    fn adjust(&mut self, base: Base, delta: i64) {
        if delta >= 0 {
            self.code.add_immediate(base, base, delta as u32);
        } else {
            self.code.sub_immediate(base, base, (-delta) as u32);
        }
    }
    fn clobber(&mut self, instruction: &Decoded) {
        if self.pin.is_some_and(|base| match base {
            Base::Gpr(reg) => instruction.writes.contains(reg),
            Base::Sp => instruction.writes_sp,
        }) {
            self.pin = None;
        }
    }
    fn mirror_immediate(&mut self, instruction: &Decoded) -> bool {
        let Some(Base::Gpr(base)) = self.pin else {
            return false;
        };
        let word = instruction.word;
        // 仅接受 64 位 ADD/SUB immediate 且 Rd==Rn==钉住基址。
        // 保留 sh/imm12/加减方向,镜像本身清 S,不会覆盖 guest NZCV。
        // W 形、不同目的寄存器和其他算术仍按保守规则撤销钉。
        if word >> 31 == 0
            || word & 0x1f800000 != 0x11000000
            || word & 31 != base.bits()
            || (word >> 5) & 31 != base.bits()
        {
            return false;
        }
        self.code
            .raw((word & !((1 << 29) | (31 << 5) | 31)) | (Reg::X16.bits() << 5) | Reg::X16.bits());
        true
    }
    fn boundary(&mut self, pc: GuestPc, symbol: RuntimeSymbol, target: ExitTarget) {
        self.aliases.leave(&mut self.code);
        self.requested(pc, ContractId(0));
        let offset = self.code.offset() as u32;
        self.runtime(symbol);
        self.exits.push(Exit {
            offset,
            target,
            contract: EntryContract::canonical(None),
            polls: true,
            linkable: false,
        });
    }
    fn direct(&mut self, target: GuestPc) {
        self.aliases.leave(&mut self.code);
        let contract = EntryContract::canonical(self.pin);
        let offset = self.code.offset() as u32;
        self.literal(
            Reg::X17,
            RelocationKind::SlotLow {
                target,
                contract: contract.id,
            },
        );
        self.code.acquire64(Reg::X17, Reg::X17);
        let miss = self.code.label();
        self.code.zero(Reg::X17, true, false, miss);
        self.code.branch_register(Reg::X17);
        self.code.bind(miss);
        self.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
        self.requested(target, contract.id);
        self.runtime(RuntimeSymbol::Dispatch);
        self.exits.push(Exit {
            offset,
            target: ExitTarget::Direct(target),
            contract,
            polls: true,
            linkable: true,
        });
    }
    fn record_return(&mut self, next: GuestPc) {
        self.code
            .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
        self.guest_constant(Reg::LR, next.0);
        self.code.store64(
            Reg::LR,
            Base::Gpr(Reg::X17),
            crate::abi::context_cache::RETURN_PC,
        );
        self.literal(
            Reg::LR,
            RelocationKind::SlotLow {
                target: next,
                contract: ContractId(0),
            },
        );
        // 在调用端取得当前入口。返回端沿用执行闸和 task 代号,
        // 避免再次追踪槽地址;未准备的入口仍由间接慢路径处理。
        self.code.acquire64(Reg::LR, Reg::LR);
        self.code.store64(
            Reg::LR,
            Base::Gpr(Reg::X17),
            crate::abi::context_cache::RETURN_ENTRY,
        );
        self.guest_constant(Reg::LR, next.0);
        if self.pin == Some(Base::Gpr(Reg::LR)) {
            self.pin = None;
        }
    }

    fn indirect(
        &mut self,
        reg: Reg,
        link: bool,
        next_pc: GuestPc,
        returning: bool,
        auth: Option<(Option<Base>, bool)>,
    ) {
        let deferred = !link && auth.is_none();
        if !deferred {
            self.code.mov(Reg::X17, self.aliases.reg(reg));
        }
        if let Some((modifier, key_b)) = auth {
            let modifier = modifier.map(|base| {
                match self.base(base) {
                    Base::Gpr(reg) => self.code.mov(Reg::X16, reg),
                    Base::Sp => self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0),
                };
                Reg::X16
            });
            self.code.authenticate(Reg::X17, modifier, key_b);
        }
        if !deferred {
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        }
        self.aliases.leave(&mut self.code);
        if link {
            self.record_return(next_pc);
        }
        if !deferred {
            self.code.small(Reg::X17, 0);
            self.code
                .store32(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTRACT);
        }
        let offset = self.code.offset() as u32;
        let miss = self.code.label();
        // 四路 task 提示优先于 radix。EOR/CBNZ 不改变 NZCV,只用
        // canonical 的两个临时寄存器。暂停后的入场先按代号清空提示,
        // 所以命中也遵守执行闸/完整入口的失效和线程迁移契约。
        let paired_hint = deferred && !ENGINE_REGS.contains(&reg);
        if !paired_hint {
            self.indirect_target(reg, deferred);
        }
        if returning && paired_hint {
            let fallback = self.code.label();
            self.code
                .load64(Reg::X16, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
            // 返回 PC 和 native 入口相邻、由同一 task 写入。当前执行
            // 闸保护入口生命周期;代号改变先清除全部 task 提示。
            self.code.load_pair64(
                Reg::X16,
                Reg::X17,
                Reg::X16,
                crate::abi::context_cache::RETURN_PC,
            );
            self.code.xor(Reg::X16, Reg::X16, reg);
            self.code.zero(Reg::X16, true, true, fallback);
            self.code.zero(Reg::X17, true, false, fallback);
            self.code.branch_register(Reg::X17);
            self.code.bind(fallback);
        } else if returning {
            let fallback = self.code.label();
            self.code
                .load64(Reg::X16, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
            self.code.load64(
                Reg::X16,
                Base::Gpr(Reg::X16),
                crate::abi::context_cache::RETURN_PC,
            );
            self.code.xor(Reg::X16, Reg::X16, Reg::X17);
            self.code.zero(Reg::X16, true, true, fallback);
            self.code
                .load64(Reg::X16, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
            self.code.load64(
                Reg::X16,
                Base::Gpr(Reg::X16),
                crate::abi::context_cache::RETURN_ENTRY,
            );
            self.code.zero(Reg::X16, true, false, fallback);
            self.code.branch_register(Reg::X16);
            self.code.bind(fallback);
        }
        for way in 0..crate::abi::context_cache::WAYS {
            let next = self.code.label();
            let field = way as u32 * crate::abi::context_cache::ENTRY_BYTES;
            self.code
                .load64(Reg::X16, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
            if paired_hint {
                // 同一 task 的唯一执行者读取相邻 PC/入口；目标仍在
                // guest 寄存器，不另存 requested_pc，也不改变 NZCV。
                self.code.load_pair64(Reg::X16, Reg::X17, Reg::X16, field);
                self.code.xor(Reg::X16, Reg::X16, reg);
                self.code.zero(Reg::X16, true, true, next);
                self.code.zero(Reg::X17, true, false, next);
                self.code.branch_register(Reg::X17);
                self.code.bind(next);
                continue;
            }
            self.code.load64(
                Reg::X16,
                Base::Gpr(Reg::X16),
                field + crate::abi::context_cache::PC,
            );
            self.code.xor(Reg::X16, Reg::X16, Reg::X17);
            self.code.zero(Reg::X16, true, true, next);
            self.code
                .load64(Reg::X16, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
            self.code.load64(
                Reg::X16,
                Base::Gpr(Reg::X16),
                field + crate::abi::context_cache::NATIVE,
            );
            self.code.zero(Reg::X16, true, false, next);
            self.code.branch_register(Reg::X16);
            self.code.bind(next);
        }
        self.literal(
            Reg::X16,
            RelocationKind::Const(Constant::Runtime(RuntimeSymbol::JumpRoot)),
        );
        self.indirect_target(reg, deferred);
        // A64 的取指对齐语义。未对齐目标走取指慢路径,不能向下取整
        // 后命中另一个合法指令的缓存入口。
        self.code.bit(Reg::X17, 0, true, miss);
        self.code.bit(Reg::X17, 1, true, miss);
        self.code
            .shift_right(Reg::X17, Reg::X17, u32::from(self.geometry.leaf_bits) + 2);
        self.code.add_shift(Reg::X16, Reg::X16, Reg::X17, 3);
        let root_read = self.code.offset();
        self.code.acquire64(Reg::X16, Reg::X16);
        self.fetch_site(root_read, next_pc, deferred.then_some(reg));
        self.code.zero(Reg::X16, true, false, miss);
        self.indirect_target(reg, deferred);
        self.code
            .extract(Reg::X17, Reg::X17, 2, u32::from(self.geometry.leaf_bits));
        self.code.add_shift(Reg::X16, Reg::X16, Reg::X17, 3);
        let leaf_read = self.code.offset();
        self.code.acquire64(Reg::X16, Reg::X16);
        self.fetch_site(leaf_read, next_pc, deferred.then_some(reg));
        self.code.zero(Reg::X16, true, false, miss);
        self.cache_indirect_target(reg, deferred, paired_hint);
        self.code.branch_register(Reg::X17);
        self.code.bind(miss);
        if deferred {
            self.indirect_target(reg, true);
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
            self.code.small(Reg::X17, 0);
            self.code
                .store32(Reg::X17, Base::Gpr(ANCHOR), tlb::CONTRACT);
        }
        self.runtime(RuntimeSymbol::Dispatch);
        self.exits.push(Exit {
            offset,
            target: ExitTarget::Indirect(reg),
            contract: EntryContract::canonical(None),
            polls: true,
            linkable: false,
        });
    }

    fn cache_indirect_target(&mut self, reg: Reg, deferred: bool, paired_hint: bool) {
        use crate::abi::context_cache;
        // radix 已返回当前执行闸保护的非空 canonical 入口。仅在提示
        // 未命中时轮换一个 task 私有槽；不改任何 guest 寄存器或 NZCV。
        self.code
            .store64(Reg::X16, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        self.code
            .load64(Reg::X16, Base::Gpr(ANCHOR), tlb::CONTEXT_CACHE);
        self.code
            .load64(Reg::X17, Base::Gpr(Reg::X16), context_cache::REPLACEMENT);
        self.code
            .add_immediate(Base::Gpr(Reg::X17), Base::Gpr(Reg::X17), 1);
        self.code
            .extract(Reg::X17, Reg::X17, 0, context_cache::WAYS.trailing_zeros());
        self.code
            .store64(Reg::X17, Base::Gpr(Reg::X16), context_cache::REPLACEMENT);
        self.code.add_shift(
            Reg::X16,
            Reg::X16,
            Reg::X17,
            context_cache::ENTRY_BYTES.trailing_zeros(),
        );
        self.code
            .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        self.code
            .store64(Reg::X17, Base::Gpr(Reg::X16), context_cache::NATIVE);
        if paired_hint {
            self.code
                .store64(reg, Base::Gpr(Reg::X16), context_cache::PC);
        } else {
            self.indirect_target(reg, deferred);
            self.code
                .store64(Reg::X17, Base::Gpr(Reg::X16), context_cache::PC);
            self.code
                .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        }
    }
    fn indirect_target(&mut self, reg: Reg, deferred: bool) {
        if deferred {
            if ENGINE_REGS.contains(&reg) {
                self.code
                    .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::home(reg.index()));
            } else {
                self.code.mov(Reg::X17, reg);
            }
        } else {
            self.code
                .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        }
    }
    fn fetch_site(&mut self, start: usize, source: GuestPc, target: Option<Reg>) {
        // 间接出口已回到 canonical 契约,包括 guest x16/x17/x28。
        let registers = core::array::from_fn(|index| {
            if [16, 17, 28].contains(&index) {
                ValueLocation::Image(tlb::home(index as u8))
            } else {
                ValueLocation::Hardware(Reg::new(index as u8).expect("现场寄存器"))
            }
        });
        self.recipes.push(FaultRecipe {
            start: start as u32,
            end: self.code.offset() as u32,
            guest_pc: source,
            registers,
            sp: ValueLocation::MappedSp,
            tpidr: ValueLocation::Image(crate::abi::TPIDR_OFFSET as u32),
            write: false,
            instruction_fetch: true,
            fetch_target: target,
            vector_spills: Vec::new(),
        });
    }
    fn branch(&mut self, instruction: &Decoded, branch: Branch) {
        let next = GuestPc(instruction.pc + 4);
        match branch {
            Branch::Direct { target, link } => {
                if link {
                    self.record_return(next);
                }
                self.direct(GuestPc(target));
            }
            Branch::Condition { target, condition } => {
                let taken = self.code.label();
                self.code.condition(condition, taken);
                self.direct(next);
                self.code.bind(taken);
                self.direct(GuestPc(target));
            }
            Branch::Compare {
                target,
                reg,
                nonzero,
                wide,
            } => {
                let taken = self.code.label();
                self.code.zero(self.aliases.reg(reg), wide, nonzero, taken);
                self.direct(next);
                self.code.bind(taken);
                self.direct(GuestPc(target));
            }
            Branch::Test {
                target,
                reg,
                bit,
                nonzero,
            } => {
                let taken = self.code.label();
                self.code.bit(self.aliases.reg(reg), bit, nonzero, taken);
                self.direct(next);
                self.code.bind(taken);
                self.direct(GuestPc(target));
            }
            Branch::Indirect {
                reg,
                link,
                returning,
            } => self.indirect(reg, link, next, returning, None),
            Branch::Authenticated {
                reg,
                modifier,
                key_b,
                link,
                returning,
            } => self.indirect(reg, link, next, returning, Some((modifier, key_b))),
        }
    }
    fn pool(&mut self) {
        self.code.align(8);
        for (label, kind) in self.literals.drain(..) {
            self.code.bind(label);
            let offset = self.code.offset() as u32;
            self.code.data(0);
            self.relocations.push(Relocation { offset, kind });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn geometry() -> Geometry {
        Geometry::for_capacity(1 << 40).unwrap()
    }

    #[test]
    fn known_targets_preserve_guest_values_and_do_not_round_unaligned_addresses() {
        for offset in [32u32, 33] {
            let words = [
                0x10000009 | ((offset & 3) << 29) | ((offset >> 2) << 5),
                0x8b010120,
                0xd61f0120,
            ];
            let emission = compile(
                GuestPc(0x10000),
                &words,
                EntryContract::canonical(None),
                geometry(),
            )
            .unwrap();
            assert_eq!(emission.source_words, words);
            assert_eq!(
                emission.exits[0].target,
                if offset == 32 {
                    ExitTarget::Direct(GuestPc(0x10020))
                } else {
                    ExitTarget::Indirect(Reg::new(9).unwrap())
                }
            );
        }
        let emission = compile(
            GuestPc(0x10000),
            &[0xd61f03e0],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.exits[0].target, ExitTarget::Indirect(Reg::ZERO));
    }

    #[test]
    fn exclusive_source_extent_keeps_both_near_and_next_page_store_paths() {
        let mut words = vec![0xffff_ffff; 1025];
        words[..3].copy_from_slice(&[0xc85f7c20, 0xb4000003 | (1023 << 5), 0xc8027c20]);
        words[1024] = 0xc8027c20;
        assert_eq!(
            required_source_words(GuestPc(0x10000), &words[..256]),
            Some(1025)
        );
        assert_eq!(source_words(GuestPc(0x10000), &words[..256]), 2);
        assert_eq!(required_source_words(GuestPc(0x10000), &words), None);
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.source_words.len(), 1025);
        for pc in [0x10008, 0x11000] {
            assert!(
                emission
                    .fault_recipes
                    .iter()
                    .any(|recipe| recipe.guest_pc == GuestPc(pc) && recipe.write)
            );
        }
        assert!(
            !emission
                .fault_recipes
                .iter()
                .any(|recipe| recipe.guest_pc == GuestPc(0x1000c))
        );
    }

    #[test]
    fn exclusive_source_extent_does_not_fuse_an_unseen_backward_path() {
        let words = [0xc85f7c20, 0xb4ffffc3, 0xc8027c20]; // cbz x3,pc-4
        assert_eq!(required_source_words(GuestPc(0x10000), &words), None);
        assert_eq!(source_words(GuestPc(0x10000), &words), 2);
    }

    #[test]
    fn instruction_sync_refetches_the_successor_instead_of_fusing_old_words() {
        let emission = compile(
            GuestPc(0x10000),
            &[0xd5033fdf, 0xd2800020, 0xd4000001],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.source_words, [0xd5033fdf]);
        assert!(emission.code.contains(&0xd5033fdf));
        assert_eq!(emission.exits.len(), 1);
        assert_eq!(
            emission.exits[0].target,
            ExitTarget::Direct(GuestPc(0x10004))
        );
        assert!(!emission.exits[0].linkable);
        assert!(emission.relocations.iter().any(|relocation| relocation.kind
            == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::InstructionSync))));
        // ISB 自身属于独占进展保证排除的指令,不能跨越它融合。
        assert_eq!(
            source_words(GuestPc(0x10000), &[0xc85f7c20, 0xd5033fdf, 0xc8027c20]),
            2
        );
        // 数据屏障不引入指令同步的运行时边界。
        assert_eq!(isa::decode(0xd5033f9f, 0).action, Action::Verbatim);
        assert_eq!(isa::decode(0xd5033fbf, 0).action, Action::Verbatim);
    }

    #[test]
    fn nonlink_indirect_hot_walk_defers_private_stores_and_keeps_fault_target() {
        let emission = compile(
            GuestPc(0x10000),
            &[0xc85f7c20, 0x91000400, 0xd61f00a0],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        let load = emission
            .fault_recipes
            .iter()
            .find(|recipe| !recipe.instruction_fetch)
            .unwrap();
        let walk = emission
            .fault_recipes
            .iter()
            .find(|recipe| recipe.instruction_fetch)
            .unwrap();
        assert_eq!(walk.fetch_target, Reg::new(5));
        for word in &emission.code[load.end as usize / 4..walk.start as usize / 4] {
            assert!(
                !matches!(isa::decode(*word, 0).action, Action::Memory(memory) if memory.write),
                "热动态出口插入辅助 store: {word:08x}"
            );
        }
    }

    #[test]
    fn exclusive_cfg_skips_embedded_data_and_closes_at_the_actual_store() {
        let words = [
            0xc85f7c20,
            0x14000002,
            0xffff_ffff,
            0x91000400,
            0xc8027c20,
            0xd4000001,
        ];
        let region = source_region(GuestPc(0x10000), &words);
        assert!(region.exclusive);
        assert_eq!(region.length, 5);
        assert!(!region.reachable.contains(&2));
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert!(
            !emission
                .fault_recipes
                .iter()
                .any(|recipe| recipe.guest_pc == GuestPc(0x10008))
        );
        assert!(
            emission
                .exits
                .iter()
                .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x10014)))
        );
    }

    #[test]
    fn checked_self_loop_returns_through_the_mandatory_entry() {
        let emission = compile_checked(
            GuestPc(0x10000),
            &[0x91000400, 0x17ffffff],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.instruction_budget, 2);
        assert!(emission.source_check_resume.unwrap() < emission.body_offset);
        assert!(emission.relocations.iter().any(|relocation| relocation.kind
            == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::SourceCheck))));
        assert!(
            emission
                .exits
                .iter()
                .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x10000)))
        );
    }

    #[test]
    fn adr_br_exclusive_path_is_fused_without_dispatch_or_helper_memory() {
        let words = [
            0x10000085, 0xc85f7c20, 0xd61f00a0, 0xffffffff, 0xc8027c20, 0xd4000001,
        ];
        let region = source_region(GuestPc(0x10000), &words);
        assert!(region.exclusive);
        assert_eq!(region.resolved.get(&2), Some(&0x10010));
        assert!(!region.reachable.contains(&3));
        let mut emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert!(
            !emission
                .exits
                .iter()
                .any(|exit| matches!(exit.target, ExitTarget::Indirect(_)))
        );
        let first = emission
            .fault_recipes
            .iter()
            .find(|site| site.guest_pc == GuestPc(0x10004))
            .unwrap();
        let last = emission
            .fault_recipes
            .iter()
            .find(|site| site.guest_pc == GuestPc(0x10010))
            .unwrap();
        assert!(
            !emission.code[first.end as usize / 4..last.start as usize / 4]
                .iter()
                .any(|word| matches!(isa::decode(*word, 0).action, Action::Memory(_)))
        );
        emission.rebase(GuestPc(0x21000));
        assert!(
            emission
                .exits
                .iter()
                .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x21014)))
        );
    }

    #[test]
    fn absolute_or_conflicting_indirect_targets_are_never_folded() {
        let absolute = [
            0xd2800285, 0xf2a00025, 0xc85f7c20, 0xd61f00a0, 0xffffffff, 0xc8027c20,
        ];
        assert!(!source_region(GuestPc(0x10000), &absolute).exclusive);
        let mut first =
            super::super::constants::transfer([None; 31], &isa::decode(0x10000085, 0x10000));
        let second =
            super::super::constants::transfer([None; 31], &isa::decode(0x100000a5, 0x10000));
        assert!(super::super::constants::merge(&mut first, second));
        assert_eq!(first[5], None);
    }

    #[test]
    fn all_gpr_pressure_does_not_insert_stores_inside_the_exclusive_pair() {
        // 编码由保存的 NDK clang oracle 核对,此测试不执行 guest。
        let mut words = vec![0xc85f7c20]; // ldxr x0,[x1]
        words.extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
        words.extend([0xc8027c20, 0xd4000001]); // stxr w2,x0,[x1];svc
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.source_bytes, 33 * 4);
        let first = emission
            .fault_recipes
            .iter()
            .find(|recipe| recipe.guest_pc.0 == 0x10000)
            .unwrap();
        let last = emission
            .fault_recipes
            .iter()
            .find(|recipe| recipe.guest_pc.0 == 0x10080)
            .unwrap();
        assert_eq!(first.vector_spills.len(), 4);
        assert!(matches!(
            first.registers[16],
            ValueLocation::VectorLane { lane: 0, .. }
        ));
        for word in &emission.code[first.end as usize / 4..last.start as usize / 4] {
            assert!(
                !matches!(isa::decode(*word, 0).action, Action::Memory(_)),
                "独占成功路径插入了辅助访存: {word:08x}"
            );
        }
    }

    #[test]
    fn virtual_tls_with_all_gpr_pressure_keeps_the_exclusive_monitor_path_store_free() {
        let mut words = vec![0xc85f7c20];
        words.extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
        words.extend([0xd51bd051, 0xd53bd05c, 0xc8027c20, 0xd4000001]);
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        let first = emission.fault_recipes.first().unwrap();
        let last = emission
            .fault_recipes
            .iter()
            .find(|recipe| recipe.guest_pc == GuestPc(0x10000 + 34 * 4))
            .unwrap();
        assert!(matches!(last.tpidr, ValueLocation::VectorLane { .. }));
        for word in &emission.code[first.end as usize / 4..last.start as usize / 4] {
            assert!(
                !matches!(isa::decode(*word, 0).action, Action::Memory(_)),
                "TLS 或寄存器交接插入了辅助访存: {word:08x}"
            );
        }
    }

    #[test]
    fn both_conditional_exclusive_store_paths_have_complete_fault_metadata() {
        let words = [
            0xc85f7c20, 0xb4000083, 0x91000400, 0xc8027c20, 0x14000003, 0xd1000400, 0xc8027c20,
            0x35ffff22,
        ];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        for pc in [0x10000, 0x1000c, 0x10018] {
            assert!(
                emission
                    .fault_recipes
                    .iter()
                    .any(|recipe| recipe.guest_pc == GuestPc(pc))
            );
        }
        for pc in [0x10010, 0x1001c] {
            assert!(
                emission
                    .exits
                    .iter()
                    .any(|exit| exit.target == ExitTarget::Direct(GuestPc(pc)))
            );
        }
    }

    #[test]
    fn exclusive_different_base_and_read_only_tls_do_not_load_private_memory() {
        let emission = compile(
            GuestPc(0x10000),
            &[0xc85f7c20, 0xaa0103e3, 0xd53bd044, 0xc8027c60, 0xd4000001],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        let first = emission.fault_recipes.first().unwrap();
        let last = emission
            .fault_recipes
            .iter()
            .find(|site| site.guest_pc == GuestPc(0x1000c))
            .unwrap();
        assert!(matches!(last.tpidr, ValueLocation::Hardware(_)));
        for word in &emission.code[first.end as usize / 4..last.start as usize / 4] {
            assert!(
                !matches!(isa::decode(*word, 0).action, Action::Memory(_)),
                "{word:08x}"
            );
        }
    }

    #[test]
    fn four_casp_aliases_temporarily_keep_the_cached_window_in_x17() {
        let mut instructions = vec![isa::decode(0xc85f7c20, 0x10000)];
        instructions.extend(
            (0..31).map(|reg| isa::decode(0x91000000 | (reg << 5) | reg, 0x10004 + reg as u64 * 4)),
        );
        let mut aliases = Aliases::allocate_vectors(&instructions).unwrap();
        let vectors = aliases.vectors.unwrap();
        let mut code = Encoder::new();
        aliases
            .begin_instruction(&mut code, &isa::decode(0x48307c3c, 0))
            .unwrap();
        assert_eq!(aliases.pairs.len(), 4);
        aliases.load_window(&mut code, Reg::X16);
        aliases.finish_instruction(&mut code);
        aliases.load_window(&mut code, Reg::X17);
        let words = code.finish().unwrap();
        let mut expected = Encoder::new();
        expected.vector_to_gpr(Reg::X17, vectors[3], 1);
        assert_eq!(words[0], expected.finish().unwrap()[0]);
        let mut expected = Encoder::new();
        expected.vector_from_gpr(vectors[3], 1, Reg::X17);
        expected.vector_to_gpr(Reg::X17, vectors[3], 1);
        let tail = expected.finish().unwrap();
        assert!(words.ends_with(&tail));
        assert!(
            !words
                .iter()
                .any(|word| matches!(isa::decode(*word, 0).action, Action::Memory(_)))
        );
    }

    #[test]
    fn vector_groups_wrap_and_are_never_borrowed() {
        use yaxpeax_arm::armv8::a64::{Instruction, Operand, SIMDSizeCode};
        let mut raw = Instruction::default();
        raw.operands[0] = Operand::SIMDRegisterGroup(SIMDSizeCode::Q, 30, SIMDSizeCode::D, 4);
        let mut decoded = isa::decode(0x91000000, 0);
        decoded.instruction = Some(raw);
        let aliases = Aliases::allocate_vectors(&[decoded]).unwrap();
        assert!(
            aliases
                .vectors
                .unwrap()
                .iter()
                .all(|vector| ![30, 31, 0, 1].contains(vector))
        );
    }

    #[test]
    fn self_loop_keeps_both_fault_positions_and_counts_unrolled_work() {
        let words = [0xf9400020, 0x91000400, 0xf9000020, 0x17fffffd];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.source_bytes, 16);
        assert_eq!(emission.instruction_budget, 8);
        let loads: Vec<_> = emission
            .fault_recipes
            .iter()
            .filter(|recipe| recipe.guest_pc == GuestPc(0x10000))
            .collect();
        assert_eq!(loads.len(), 2);
        assert!(loads[0].end < loads[1].start);
    }
    #[test]
    fn stable_loop_computes_the_address_before_its_backedge_target() {
        let emission = compile(
            GuestPc(0x10000),
            &[0xf9400020, 0x91000400, 0xf9000020, 0x17fffffd],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        let mut address = Encoder::new();
        address.add(Reg::X16, Reg::new(1).unwrap(), Reg::X17);
        let address = address.finish().unwrap()[0];
        let positions: Vec<_> = emission
            .code
            .iter()
            .enumerate()
            .filter(|(_, word)| **word == address)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(positions.len(), 1);
        let head = emission
            .code
            .iter()
            .enumerate()
            .filter_map(
                |(index, word)| match isa::decode(*word, index as u64 * 4).action {
                    Action::Branch(Branch::Direct {
                        target,
                        link: false,
                    }) if target < index as u64 * 4 => Some(target as usize / 4),
                    _ => None,
                },
            )
            .next_back()
            .unwrap();
        assert!(positions[0] < head, "循环内不能重新计算稳定地址");
    }
    #[test]
    fn call_return_uses_a_replaceable_canonical_slot() {
        let emission = compile(
            GuestPc(0x10000),
            &[0x94000010],
            EntryContract::canonical(Some(Base::Gpr(Reg::LR))),
            geometry(),
        )
        .unwrap();
        assert!(emission.relocations.iter().any(|relocation| matches!(
            relocation.kind,
            RelocationKind::SlotLow {
                target: GuestPc(0x10004),
                contract: ContractId(0)
            }
        )));
        assert!(emission.exits.iter().all(|exit| exit.contract.pin
            != Some(Pin {
                logical_base: Base::Gpr(Reg::LR),
                native_reg: Reg::X16
            })));
    }

    #[test]
    fn ic_address_fault_has_the_original_guest_pc_and_full_recipe() {
        let emission = compile(
            GuestPc(0x10000),
            &[0xd50b7520],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(emission.fault_recipes.len(), 1);
        let site = &emission.fault_recipes[0];
        assert_eq!(site.guest_pc, GuestPc(0x10000));
        assert_eq!(site.end - site.start, 4);
        assert_eq!(emission.code[site.start as usize / 4], 0xd50b7530);
    }

    #[test]
    fn mapped_sp_writeback_invalidates_an_inherited_sp_pin() {
        let words = [0xf81f8fe0]; // str x0,[sp,#-8]!
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(Some(Base::Sp)),
            geometry(),
        )
        .unwrap();
        assert!(
            emission
                .exits
                .iter()
                .all(|exit| exit.contract.pin.is_none())
        );
    }

    #[test]
    fn immediate_base_mirrors_preserve_shift_and_guest_flags() {
        let base_load = 0xf9400000 | (28 << 5) | 17 | ((tlb::WINDOW_BASE / 8) << 10);
        for arithmetic in [
            0x91002000u32,
            0xb1002000,
            0xd1002000,
            0xf1002000,
            0x91400400,
        ] {
            let emission = compile(
                GuestPc(0x10000),
                &[0xf9400002, arithmetic, 0xf9400003, 0xd4000001],
                EntryContract::canonical(None),
                geometry(),
            )
            .unwrap();
            assert_eq!(
                emission
                    .code
                    .iter()
                    .filter(|word| **word == base_load)
                    .count(),
                1
            );
            let original = emission
                .code
                .iter()
                .position(|word| *word == arithmetic)
                .unwrap();
            let mirror = (arithmetic & !((1 << 29) | (31 << 5) | 31)) | (16 << 5) | 16;
            assert_eq!(emission.code[original + 1], mirror);
        }
        let emission = compile(
            GuestPc(0x10000),
            &[0xf9400002, 0x11002000, 0xf9400003, 0xd4000001],
            EntryContract::canonical(None),
            geometry(),
        )
        .unwrap();
        assert_eq!(
            emission
                .code
                .iter()
                .filter(|word| **word == base_load)
                .count(),
            2
        );
    }

    #[test]
    fn sp_load_rebuilds_an_inherited_pin_for_its_destination() {
        let emission = compile(
            GuestPc(0x10000),
            &[0xf9400be0, 0xf9400003, 0xd4000001],
            EntryContract::canonical(Some(Base::Gpr(Reg::new(0).unwrap()))),
            geometry(),
        )
        .unwrap();
        let first = emission
            .fault_recipes
            .iter()
            .find(|r| r.guest_pc == GuestPc(0x10000))
            .unwrap();
        let second = emission
            .fault_recipes
            .iter()
            .find(|r| r.guest_pc == GuestPc(0x10004))
            .unwrap();
        assert!(
            second.start > first.end,
            "SP load changed x0 but reused its old pin"
        );
        let rebuilding = &emission.code[first.end as usize / 4..second.start as usize / 4];
        assert!(rebuilding.contains(&0x8b110010)); // add x16,x0,x17
    }
    #[test]
    fn exclusive_path_can_abandon_its_reservation_with_a_guest_call() {
        let words = [0xc85f7c20, 0xb5000062, 0xc8037c20, 0xd65f03c0, 0x94000004];
        let emission = compile(
            GuestPc(0x10000),
            &words,
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 20).unwrap(),
        )
        .unwrap();
        assert_eq!(emission.source_words, words);
        assert!(
            emission
                .exits
                .iter()
                .any(|exit| exit.target == ExitTarget::Direct(GuestPc(0x10020)))
        );
    }
}
