//! 基本块编译。访存只替换地址基址;写回、PC、SP 和传给 syscall 的值
//! 保持逻辑地址。编译阶段的寄存器计划与故障回译使用同一份映射。
//!
//! Compiler 的实现按顺序分为两段:指令、自循环、区域内分支、轮询与字面量池;
//! 块出口(直接出口与延迟直连补丁点、调用/返回配对、间接跳转查表)。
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
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
};

mod aliases;
mod hot;
pub use hot::{RegionCompilation, RegionGoal, compile_region};
mod region;
#[cfg(test)]
mod tests;

use aliases::Aliases;
pub(crate) use region::DecodedBlock;
use region::{ends_block, is_self_loop, loop_target};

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

/// 一个块只处理完整指令,遇到控制流/系统边界立即终止。输入由 runtime
/// 从实际映射读出,这里不读取客体内存,也不发射访存边界检查。
pub fn compile(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
) -> Result<Emission, CompileError> {
    DecodedBlock::new(pc, words).compile(entry, geometry, false)
}
pub fn compile_checked(
    pc: GuestPc,
    words: &[u32],
    entry: EntryContract,
    geometry: Geometry,
) -> Result<Emission, CompileError> {
    DecodedBlock::new(pc, words).compile(entry, geometry, true)
}
fn compile_impl(
    source: &DecodedBlock<'_>,
    entry: EntryContract,
    geometry: Geometry,
    check_source: bool,
    tier: CodeTier,
) -> Result<Emission, CompileError> {
    let pc = source.pc;
    let words = source.words();
    if words.is_empty() || pc.0 & 3 != 0 {
        return Err(CompileError::Input);
    }
    let mut instructions = Vec::new();
    let mut touches = RegSet::default();
    let mut vector_dirty = false;
    let region = &source.region;
    let length = region.length;
    let track_targets = !region.exclusive
        && matches!(
            source.instruction(length - 1).action,
            Action::Branch(Branch::Indirect {
                link: false,
                returning: false,
                ..
            })
        );
    let mut facts = [None; 31];
    for index in 0..length {
        if !region.reachable.contains(&index) {
            continue;
        }
        let mut instruction = source.instruction(index).clone();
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
    let tier = if tier == CodeTier::Profiling
        && !instructions.last().is_some_and(|instruction| {
            matches!(
                instruction.action,
                Action::Branch(
                    Branch::Direct { link: true, .. }
                        | Branch::Indirect {
                            returning: false,
                            ..
                        }
                )
            )
        }) {
        CodeTier::Plain
    } else {
        tier
    };
    let aliases = Aliases::allocate(touches, &instructions)?;
    let long_block = instructions.len() > MAX_UNPOLLED_INSTRUCTIONS as usize;
    let mut interval_targets = BTreeSet::new();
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
        recovery_states: Vec::new(),
        recovery_index: HashMap::new(),
        exits: Vec::new(),
        entry,
        pin: entry.pin.map(|pin| pin.logical_base),
        aliases,
        pc,
        geometry,
        region_end: pc.0 + length as u64 * 4,
        internal: BTreeMap::new(),
        back_targets: BTreeSet::new(),
        cold: Vec::new(),
        tier,
    };
    if fused {
        for instruction in &instructions {
            let label = compiler.code.label();
            compiler.internal.insert(instruction.pc, label);
        }
        for instruction in &instructions {
            let Action::Branch(branch) = instruction.action else {
                continue;
            };
            let Some(target) = loop_target(branch) else {
                continue;
            };
            if compiler.internal.contains_key(&target) {
                if target <= instruction.pc {
                    compiler.back_targets.insert(target);
                }
                if long_block {
                    interval_targets.insert(target);
                }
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
    compiler.poll(pc, entry.id);
    let body_offset = compiler.code.offset() as u32;
    compiler.enter_aliases();
    let unrolled = !check_source && is_self_loop(pc, &instructions);
    if unrolled {
        compiler.self_loop(&instructions, |compiler, next| compiler.direct(next))?;
    } else {
        let mut unpolled = 0;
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
            if long_block {
                if compiler.back_targets.contains(&instruction.pc) {
                    if check_source {
                        // 顺序前驱跳过上面的回边源码检查，仍须遵守轮询预算。
                        compiler.region_poll(GuestPc(instruction.pc));
                    }
                    unpolled = 0;
                } else if unpolled == MAX_UNPOLLED_INSTRUCTIONS
                    || interval_targets.contains(&instruction.pc)
                {
                    // 每个内部目标也是安全点，前向边不能跳过周期轮询。
                    // 使用已有区域冷出口；普通独占路径只增加load/branch。
                    compiler.region_poll(GuestPc(instruction.pc));
                    unpolled = 0;
                }
                unpolled += 1;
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
    compiler.cold_paths();
    compiler.pool();
    let source: Vec<u8> = words[..length]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let emission = Emission {
        guest_pc: pc,
        tier,
        preferred_target: None,
        source_bytes: source.len() as u32,
        instruction_budget: length as u32
            * if unrolled {
                Compiler::loop_copies(&instructions) as u32
            } else {
                1
            },
        source_hash: xxhash_rust::xxh3::xxh3_64(&source),
        source_words: words[..length].to_vec(),
        additional_sources: Vec::new(),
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
        root_loop: false,
    };
    emission.validate().map_err(CompileError::Metadata)?;
    Ok(emission)
}

struct Compiler {
    code: Encoder,
    literals: Vec<(Label, RelocationKind)>,
    relocations: Vec<Relocation>,
    recipes: Vec<FaultRecipe>,
    recovery_states: Vec<RecoveryState>,
    /// 桶中只存状态索引,命中后精确核对,不复制完整恢复状态作键。
    recovery_index: HashMap<u64, Vec<u32>>,
    exits: Vec<Exit>,
    entry: EntryContract,
    pin: Option<Base>,
    aliases: Aliases,
    pc: GuestPc,
    geometry: Geometry,
    region_end: u64,
    internal: BTreeMap<u64, Label>,
    back_targets: BTreeSet<u64>,
    cold: Vec<Cold>,
    tier: CodeTier,
}

/// 推迟到块尾发射的冷路径。
enum Cold {
    ReturnOverflow {
        label: Label,
        resume: Label,
    },
    ReturnMiss {
        label: Label,
        slow: Label,
        restore_lr: bool,
    },
    /// 块入口轮询命中:按入口契约交给安全点。
    Safepoint {
        label: Label,
        pc: GuestPc,
        contract: ContractId,
    },
    /// 区域内轮询命中:先按当时的别名状态归还寄存器。
    RegionMiss {
        label: Label,
        aliases: Aliases,
        reg: Reg,
        target_stored: bool,
    },
    DirectExit {
        label: Label,
        aliases: Aliases,
        target: GuestPc,
    },
    RegionSafepoint {
        label: Label,
        pc: GuestPc,
        aliases: Aliases,
    },
}

impl Compiler {
    fn enter_aliases(&mut self) {
        self.aliases.enter(&mut self.code);
        if let Some((reg, page)) = self.aliases.literal_base {
            self.literal(
                reg,
                RelocationKind::MapAddress(page.wrapping_sub(self.pc.0) as i64),
            );
        }
    }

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
            recovery_states: Vec::new(),
            recovery_index: HashMap::new(),
            exits: Vec::new(),
            entry: self.entry,
            pin,
            aliases: self.aliases.clone(),
            pc: self.pc,
            geometry: self.geometry,
            region_end: self.region_end,
            internal: BTreeMap::new(),
            back_targets: BTreeSet::new(),
            cold: Vec::new(),
            tier: self.tier,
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
    /// 以64条逻辑指令选择展开份数（2～16份），再按轮询预算减份。
    /// 每份仍判断原条件并单独登记故障，回边轮询不越过这批展开工作。
    fn loop_copies(instructions: &[Decoded]) -> usize {
        (64 / instructions.len())
            .clamp(2, 16)
            .min((MAX_UNPOLLED_INSTRUCTIONS as usize / instructions.len()).max(1))
    }
    fn self_loop(
        &mut self,
        instructions: &[Decoded],
        next: impl Fn(&mut Self, GuestPc),
    ) -> Result<(), CompileError> {
        let last = instructions.last().ok_or(CompileError::Input)?;
        let original_aliases = self.aliases.clone();
        let mut exits = Vec::new();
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
        self.region_poll(GuestPc(instructions[0].pc));
        let copies = Self::loop_copies(instructions);
        for iteration in 0..copies {
            for (index, instruction) in instructions[..instructions.len() - 1].iter().enumerate() {
                if index != 0 && index.is_multiple_of(MAX_UNPOLLED_INSTRUCTIONS as usize) {
                    self.region_poll(GuestPc(instruction.pc));
                }
                self.aliases
                    .begin_instruction(&mut self.code, instruction)?;
                self.instruction(instruction)?;
                self.aliases.finish_instruction(&mut self.code);
            }
            let last_index = instructions.len() - 1;
            if last_index != 0 && last_index.is_multiple_of(MAX_UNPOLLED_INSTRUCTIONS as usize) {
                self.region_poll(GuestPc(last.pc));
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
            let unconditional = matches!(
                branch,
                Branch::Direct { link: false, .. }
                    | Branch::Condition {
                        condition: 14..=15,
                        ..
                    }
            );
            if unconditional {
                if iteration + 1 == copies {
                    self.code.branch(head);
                }
                continue;
            }
            let exit = self.code.label();
            let invert = iteration + 1 != copies;
            let target = if invert { exit } else { head };
            match branch {
                Branch::Condition { condition, .. } => {
                    self.code.condition(condition ^ u8::from(invert), target)
                }
                Branch::Compare {
                    reg, wide, nonzero, ..
                } => self
                    .code
                    .zero(self.aliases.reg(reg), wide, nonzero ^ invert, target),
                Branch::Test {
                    reg, bit, nonzero, ..
                } => self
                    .code
                    .bit(self.aliases.reg(reg), bit, nonzero ^ invert, target),
                _ => return Err(CompileError::Input),
            };
            exits.push((exit, self.aliases.clone(), self.pin));
        }
        let end_pin = self.pin;
        for (label, aliases, pin) in exits.into_iter().rev() {
            self.code.bind(label);
            self.aliases = aliases;
            self.pin = pin;
            next(self, GuestPc(last.pc + 4));
        }
        self.aliases = original_aliases;
        self.pin = end_pin;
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
        let label = self.code.label();
        self.code.load32(Reg::X17, Base::Gpr(ANCHOR), tlb::PENDING);
        self.code.zero(Reg::X17, false, true, label);
        // 只在实际暂停/中断时归还别名。正常独占序列不产生辅助 store。
        self.cold.push(Cold::RegionSafepoint {
            label,
            pc,
            aliases: self.aliases.clone(),
        });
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
    fn sample(&mut self, symbol: RuntimeSymbol, target: Option<GuestPc>) {
        if let Some(target) = target {
            self.requested(target, ContractId(0));
        }
        let resume = self.code.label();
        self.literal(Reg::X16, RelocationKind::Const(Constant::BlockIdentity));
        self.code
            .store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PROFILE_IDENTITY);
        self.literal(Reg::X16, RelocationKind::Const(Constant::ProfileIndex));
        self.code
            .store32(Reg::X16, Base::Gpr(ANCHOR), tlb::PROFILE_INDEX);
        self.code.address(Reg::X17, resume);
        self.code
            .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::PROFILE_RESUME);
        self.runtime(symbol);
        self.code.bind(resume);
        self.code.bti();
        self.pin = None;
    }
    fn runtime(&mut self, symbol: RuntimeSymbol) {
        self.literal(Reg::X16, RelocationKind::Const(Constant::Runtime(symbol)));
        self.code.branch_register(Reg::X16);
    }
    fn requested(&mut self, pc: GuestPc, contract: ContractId) {
        self.guest_constant(Reg::X17, pc.0);
        self.code
            .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        self.request_contract(contract);
    }
    fn request_contract(&mut self, contract: ContractId) {
        let value = if contract.0 == 0 {
            Reg::ZERO
        } else {
            self.code.small(Reg::X17, contract.0);
            Reg::X17
        };
        self.code.store32(value, Base::Gpr(ANCHOR), tlb::CONTRACT);
    }
    /// 入口轮询。热路径只有一次读取和一条不跳转的 CBNZ,安全点出口放在
    /// 发射物末尾(见 [`Self::cold_paths`])。
    fn poll(&mut self, pc: GuestPc, contract: ContractId) {
        let label = self.code.label();
        self.code.load32(Reg::X17, Base::Gpr(ANCHOR), tlb::PENDING);
        self.code.zero(Reg::X17, false, true, label);
        self.cold.push(Cold::Safepoint {
            label,
            pc,
            contract,
        });
    }
    /// 正常执行不经过的代码集中在块尾,热路径的条件分支因此都不跳转。
    fn cold_paths(&mut self) {
        for path in core::mem::take(&mut self.cold) {
            match path {
                Cold::ReturnOverflow { label, resume } => {
                    self.code.bind(label);
                    self.code.small(Reg::X16, 0);
                    self.code.branch(resume);
                }
                Cold::ReturnMiss {
                    label,
                    slow,
                    restore_lr,
                } => {
                    self.code.bind(label);
                    if restore_lr {
                        self.code
                            .load64(Reg::LR, Base::Gpr(ANCHOR), tlb::spill(Reg::LR.index()));
                    }
                    self.code
                        .store32(Reg::ZERO, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
                    self.code.branch(slow);
                }
                Cold::Safepoint {
                    label,
                    pc,
                    contract,
                } => {
                    self.code.bind(label);
                    self.requested(pc, contract);
                    self.code.store64(Reg::X16, Base::Gpr(ANCHOR), tlb::PIN);
                    self.runtime(RuntimeSymbol::Safepoint);
                }
                Cold::RegionMiss {
                    label,
                    aliases,
                    reg,
                    target_stored,
                } => {
                    self.code.bind(label);
                    aliases.leave(&mut self.code);
                    if !target_stored {
                        self.indirect_target(reg, true);
                        self.code
                            .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
                    }
                    self.request_contract(ContractId(0));
                    self.sample(RuntimeSymbol::RegionMissCounter, None);
                    let offset = self.code.offset() as u32;
                    self.runtime(RuntimeSymbol::Dispatch);
                    self.exits.push(Exit {
                        offset,
                        target: ExitTarget::Indirect(reg),
                        contract: EntryContract::canonical(None),
                        polls: true,
                        linkable: false,
                    });
                }
                Cold::DirectExit {
                    label,
                    aliases,
                    target,
                } => {
                    self.code.bind(label);
                    aliases.leave(&mut self.code);
                    self.pin = None;
                    self.exit_direct(target);
                }
                Cold::RegionSafepoint { label, pc, aliases } => {
                    self.code.bind(label);
                    aliases.leave(&mut self.code);
                    self.requested(pc, ContractId(0));
                    self.runtime(RuntimeSymbol::Safepoint);
                }
            }
        }
    }
    fn intern_recovery(&mut self, state: RecoveryState) -> u32 {
        if let Some((index, last)) = self.recovery_states.iter().enumerate().next_back()
            && *last == state
        {
            return u32::try_from(index).expect("recovery index capacity");
        }
        let mut hasher = xxhash_rust::xxh3::Xxh3::new();
        state.hash(&mut hasher);
        let indices = self.recovery_index.entry(hasher.digest()).or_default();
        if let Some(index) = indices
            .iter()
            .copied()
            .find(|index| self.recovery_states[*index as usize] == state)
        {
            return index;
        }
        let index = u32::try_from(self.recovery_states.len()).expect("故障恢复状态索引容量");
        self.recovery_states.push(state);
        indices.push(index);
        index
    }
    fn recovery(&self) -> RecoveryState {
        RecoveryState {
            registers: self.aliases.locations(),
            sp: ValueLocation::MappedSp,
            tpidr: self.aliases.tls_location(),
            vector_spills: self.aliases.vector_spills(),
        }
    }
    fn memory_site(&mut self, instruction: &Decoded, start: usize, write: bool) {
        self.memory_site_with_recovery(instruction, start, write, self.recovery());
    }
    fn memory_site_with_recovery(
        &mut self,
        instruction: &Decoded,
        start: usize,
        write: bool,
        recovery: RecoveryState,
    ) {
        let state_index = self.intern_recovery(recovery);
        self.recipes.push(FaultRecipe {
            start: start as u32,
            end: self.code.offset() as u32,
            guest_pc: GuestPc(instruction.pc),
            state_index,
            write,
            instruction_fetch: false,
            fetch_target: None,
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
        if let (Base::Gpr(reg), Some(ValueLocation::Hardware(window))) =
            (self.base(base), self.aliases.window)
        {
            self.code.add(Reg::X16, reg, window);
            self.pin = Some(base);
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
                let mapped =
                    matches!(memory.base,Base::Gpr(base) if self.aliases.mapped_base==Some(base));
                // LLVM BaseLoadStoreUI -> LoadStore*RO: size/V/opc 保留，
                // 零偏移改用无伸展、无缩放的 [B,G]，有效地址仍为 B+G。
                let indexed = instruction.word & 0x3b3ffc00 == 0x39000000
                    && memory.base != Base::Sp
                    && memory.atomic == Atomic::None
                    && memory.writeback == Writeback::None
                    && matches!(self.aliases.window, Some(ValueLocation::Hardware(_)));
                let start = if mapped {
                    let start = self.code.offset();
                    self.code
                        .raw(rename::rename(instruction.word, &self.aliases.map)?);
                    start
                } else if indexed {
                    let Some(ValueLocation::Hardware(window)) = self.aliases.window else {
                        unreachable!()
                    };
                    let Base::Gpr(base) = memory.base else {
                        unreachable!()
                    };
                    let start = self.code.offset();
                    let word = rename::rename(instruction.word, &self.aliases.map)?;
                    let base = self.aliases.reg(base);
                    self.code.raw(
                        (word & 0xfec0001f)
                            | 0x00206800
                            | (base.bits() << 16)
                            | (window.bits() << 5),
                    );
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
                let mut recovery = self.recovery();
                if memory.writeback != Writeback::None
                    && let Base::Gpr(base) = memory.base
                {
                    // 硬件在异常入口留下什么写回值,就还原什么值;
                    // 不假定所有 CPU 的中止都发生在写回之前。
                    recovery.registers[base.index() as usize] = ValueLocation::Mapped(if mapped {
                        self.aliases.reg(base)
                    } else {
                        Reg::X16
                    });
                }
                self.memory_site_with_recovery(instruction, start, memory.write, recovery);
                match if memory.base == Base::Sp || mapped {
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
                if (memory.base == Base::Sp || mapped)
                    && memory.writeback != Writeback::None
                    && self.pin == Some(memory.base)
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
                let (base, offset) = if let Some((reg, page)) = self.aliases.literal_base
                    && address & !4095 == page
                    && address.is_multiple_of(u64::from(bytes))
                {
                    (reg, ((address - page) / u64::from(bytes)) as u32)
                } else {
                    self.literal(
                        Reg::X16,
                        RelocationKind::MapAddress(address.wrapping_sub(self.pc.0) as i64),
                    );
                    (Reg::X16, 0)
                };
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
                    .raw(opcode | (offset << 10) | (base.bits() << 5) | target.bits());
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
            Action::StackArithmetic => {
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
                let mut recovery = self.recovery();
                recovery.sp = ValueLocation::HardwareSp;
                self.memory_site_with_recovery(instruction, start, false, recovery);
                self.code.add_immediate(Base::Gpr(Reg::X16), Base::Sp, 0);
                self.aliases.load_window(&mut self.code, Reg::X17);
                self.code.add(Reg::X16, Reg::X16, Reg::X17);
                self.code.add_immediate(Base::Sp, Base::Gpr(Reg::X16), 0);
                self.pin = None;
            }
            Action::Verbatim => {
                let word = rename::rename(instruction.word, &self.aliases.map)?;
                let start = self.code.offset();
                if let Some(base) = self.aliases.mapped_base
                    && let Some((dst, src)) = Aliases::plain_move(instruction.word)
                    && dst != src
                    && (dst == base || src == base)
                {
                    // MOV 穿过地址表示边界时只投影这一份值，基址继续保留 B+G。
                    self.aliases.load_window(&mut self.code, Reg::X17);
                    let native_dst = self.aliases.reg(dst);
                    let native_src = self.aliases.reg(src);
                    if dst == base {
                        self.code.add(native_dst, native_src, Reg::X17);
                    } else {
                        self.code.sub(native_dst, native_src, Reg::X17);
                    }
                } else {
                    self.code.raw(word);
                }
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
            Action::Branch(branch) => self.branch(instruction, branch, None),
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
    fn pool(&mut self) {
        self.code.align(8);
        for (label, kind) in self.literals.drain(..) {
            self.code.bind(label);
            let offset = self.code.offset() as u32;
            self.code.data(0);
            self.relocations.push(Relocation { offset, kind });
        }
    }

    // —— 块出口 ——

    fn direct(&mut self, target: GuestPc) {
        self.aliases.leave(&mut self.code);
        self.exit_direct(target);
    }
    /// 已处于 canonical 现场的直接出口:不再归还寄存器别名。
    /// 出口首字是 NOP 补丁点:目标发布后改成直接 B(见 arena::lifecycle),
    /// 之前经可替换入口槽转移。
    fn exit_direct(&mut self, target: GuestPc) {
        let contract = EntryContract::canonical(self.pin);
        let offset = self.code.offset() as u32;
        self.code.nop();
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
    /// x16 = 分支目标表中 `key` 所在槽的地址。key 不能是 x16。
    fn branch_slot(&mut self, key: Reg) {
        use crate::abi::branch_cache::{FOLD_SHIFT, HINT_BYTES, INDEX_BITS, SECOND_FOLD_SHIFT};
        debug_assert_ne!(key, Reg::X16);
        // x17 保存原目标时不能覆盖它：慢路径补填和引擎寄存器出口
        // 还需完整 key。其余路径用 BFI，表基址对齐由 EngineTlb 保证。
        let hash = if key == Reg::X17 { Reg::X16 } else { Reg::X17 };
        self.code.xor_shift_right(hash, key, key, FOLD_SHIFT);
        self.code
            .xor_shift_right(hash, hash, key, SECOND_FOLD_SHIFT);
        if key == Reg::X17 {
            self.code.extract(Reg::X16, Reg::X16, 0, INDEX_BITS);
            self.code
                .add_shift(Reg::X16, ANCHOR, Reg::X16, HINT_BYTES.trailing_zeros());
            self.code.add_pages(Reg::X16, Reg::X16, tlb::TARGET_PAGE);
        } else {
            self.code.add_pages(Reg::X16, ANCHOR, tlb::TARGET_PAGE);
            self.code
                .insert(Reg::X16, hash, HINT_BYTES.trailing_zeros(), INDEX_BITS);
        }
    }

    /// canonical 调用现场压入返回记录，再以宿主 BL 进入调用桩。
    /// 续点可重建调用者区域的别名，也可走逻辑后继的可替换入口。
    ///
    /// 返回时调用桩已绑定:x17 仍保存逻辑返回地址,x30 尚未写入。
    fn enter_call(&mut self, next: GuestPc, continuation: Option<Label>) {
        use crate::abi::branch_cache::{RETURN_BYTES, RETURN_FRAME_BYTES, RETURN_PC, RETURN_SP};
        let pad = self.code.label();
        let stub = self.code.label();
        let overflow = self.code.label();
        let reserve = self.code.label();
        self.guest_constant(Reg::X17, next.0);
        self.code
            .load32(Reg::X16, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
        self.code.bit(
            Reg::X16,
            RETURN_BYTES.trailing_zeros() as u8,
            true,
            overflow,
        );
        self.code.bind(reserve);
        self.code
            .add_immediate(Base::Gpr(Reg::X16), Base::Gpr(Reg::X16), RETURN_FRAME_BYTES);
        self.code
            .store32(Reg::X16, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
        self.code.add(Reg::X16, ANCHOR, Reg::X16);
        self.code.add_pages(Reg::X16, Reg::X16, tlb::RETURN_PAGE);
        self.code
            .sub_immediate(Base::Gpr(Reg::X16), Base::Gpr(Reg::X16), RETURN_FRAME_BYTES);
        self.code.address(Reg::LR, pad);
        self.code
            .store_pair64(Reg::X17, Reg::LR, Reg::X16, RETURN_PC);
        self.code.add_immediate(Base::Gpr(Reg::LR), Base::Sp, 0);
        self.code.store64(Reg::LR, Base::Gpr(Reg::X16), RETURN_SP);
        self.cold.push(Cold::ReturnOverflow {
            label: overflow,
            resume: reserve,
        });
        // x16 已被覆盖,后续出口不能携带地址钉。
        self.pin = None;
        self.code.call(stub);
        self.code.bind(pad);
        if let Some(continuation) = continuation {
            self.poll(next, ContractId(0));
            self.enter_aliases();
            self.code.branch(continuation);
        } else {
            self.exit_direct(next);
        }
        self.code.bind(stub);
    }

    fn return_fast(&mut self, reg: Reg, slow: Label) {
        use crate::abi::branch_cache::{RETURN_FRAME_BYTES, RETURN_PC, RETURN_SP};
        let miss = self.code.label();
        // 非标准 RET x16/x17/x28 的目标在 home 中。暂借 LR，命中和
        // 失配均恢复原值；常见 RET x30 不需要这次保存/恢复。
        let restore_lr = ENGINE_REGS.contains(&reg);
        let target = if restore_lr {
            self.code
                .store64(Reg::LR, Base::Gpr(ANCHOR), tlb::spill(Reg::LR.index()));
            self.code
                .load64(Reg::LR, Base::Gpr(ANCHOR), tlb::home(reg.index()));
            Reg::LR
        } else {
            reg
        };
        self.code
            .load32(Reg::X16, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
        self.code.zero(Reg::X16, false, false, miss);
        self.code
            .sub_immediate(Base::Gpr(Reg::X16), Base::Gpr(Reg::X16), RETURN_FRAME_BYTES);
        self.code
            .store32(Reg::X16, Base::Gpr(ANCHOR), tlb::RETURN_DEPTH);
        self.code.add(Reg::X16, ANCHOR, Reg::X16);
        self.code.add_pages(Reg::X16, Reg::X16, tlb::RETURN_PAGE);
        self.code.load64(Reg::X17, Base::Gpr(Reg::X16), RETURN_SP);
        self.code.sub_sp(Reg::X17, Reg::X17);
        self.code.zero(Reg::X17, true, true, miss);
        self.code
            .load_pair64(Reg::X16, Reg::X17, Reg::X16, RETURN_PC);
        self.code.xor(Reg::X16, Reg::X16, target);
        self.code.zero(Reg::X16, true, true, miss);
        if restore_lr {
            self.code
                .load64(Reg::LR, Base::Gpr(ANCHOR), tlb::spill(Reg::LR.index()));
        }
        self.code.return_register(Reg::X17);
        self.cold.push(Cold::ReturnMiss {
            label: miss,
            slow,
            restore_lr,
        });
    }

    fn indirect(
        &mut self,
        reg: Reg,
        link: bool,
        next_pc: GuestPc,
        returning: bool,
        continuation: Option<Label>,
    ) {
        // 无 link 的出口把目标留在 guest 寄存器(deferred);BLR 把目标写入
        // requested_pc,LR 改写后仍可取回。guest 不暴露 PAuth,带认证的
        // 分支在解码时已拒绝。
        let deferred = !link;
        if !deferred {
            self.code.mov(Reg::X17, self.aliases.reg(reg));
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
        }
        self.aliases.leave(&mut self.code);
        if !deferred {
            self.request_contract(ContractId(0));
        }
        if deferred && self.tier == CodeTier::Profiling {
            self.indirect_target(reg, true);
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
            self.request_contract(ContractId(0));
            self.sample(RuntimeSymbol::ProfileCounter, None);
        }
        let offset = self.code.offset() as u32;
        let slow = self.code.label();
        if returning {
            self.return_fast(reg, slow);
        } else if link {
            self.enter_call(next_pc, continuation);
            if self.tier == CodeTier::Profiling {
                self.guest_constant(Reg::LR, next_pc.0);
                self.sample(RuntimeSymbol::ProfileCounter, None);
            }
            // 调用桩:guest LR 尚未写入,借 x30 保存目标完成查表。
            self.code
                .load64(Reg::LR, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
            self.branch_slot(Reg::LR);
            self.code.load_pair64(Reg::X16, Reg::X17, Reg::X16, 0);
            self.code.xor(Reg::X16, Reg::X16, Reg::LR);
            let hit = self.code.label();
            self.code.zero(Reg::X16, true, false, hit);
            self.guest_constant(Reg::LR, next_pc.0);
            self.code.branch(slow);
            self.code.bind(hit);
            self.guest_constant(Reg::LR, next_pc.0);
            self.code.branch_register(Reg::X17);
        } else if !ENGINE_REGS.contains(&reg) {
            // 目标仍在 guest 寄存器:直接映射表一次比较。EOR/CBNZ 不改 NZCV。
            self.branch_slot(reg);
            self.code.load_pair64(Reg::X16, Reg::X17, Reg::X16, 0);
            self.code.xor(Reg::X16, Reg::X16, reg);
            self.code.zero(Reg::X16, true, true, slow);
            self.leave_to(Reg::X17, returning);
        } else {
            // guest x16/x17/x28 在保存槽:先比较 PC,命中后重新定位入口。
            self.indirect_target(reg, true);
            self.branch_slot(Reg::X17);
            self.code.load64(Reg::X16, Base::Gpr(Reg::X16), 0);
            self.code.xor(Reg::X16, Reg::X16, Reg::X17);
            self.code.zero(Reg::X16, true, true, slow);
            self.branch_slot(Reg::X17);
            self.code.load64(Reg::X17, Base::Gpr(Reg::X16), 8);
            self.leave_to(Reg::X17, returning);
        }
        self.code.bind(slow);
        let miss = self.code.label();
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
        if returning {
            // 普通入口不属于任何一次调用，不填入返回栈。
            self.code.mov(Reg::X17, Reg::X16);
        } else {
            self.fill_target(reg, deferred);
        }
        self.leave_to(Reg::X17, returning);
        self.code.bind(miss);
        if deferred {
            self.indirect_target(reg, true);
            self.code
                .store64(Reg::X17, Base::Gpr(ANCHOR), tlb::REQUESTED_PC);
            self.request_contract(ContractId(0));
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

    /// guest 返回用 RET,硬件返回栈与调用点的 BL 保持同步;其余用 BR。
    fn leave_to(&mut self, native: Reg, returning: bool) {
        if returning {
            self.code.return_register(native);
        } else {
            self.code.branch_register(native);
        }
    }

    /// radix 命中后(x16 = canonical 入口)把目标补入间接跳转表。
    /// 结束时 x17 = 入口;不改任何 guest 寄存器或 NZCV。
    fn fill_target(&mut self, reg: Reg, deferred: bool) {
        self.code
            .store64(Reg::X16, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        self.indirect_target(reg, deferred);
        self.branch_slot(Reg::X17);
        self.code.store64(Reg::X17, Base::Gpr(Reg::X16), 0);
        self.code
            .load64(Reg::X17, Base::Gpr(ANCHOR), tlb::INDIRECT_NATIVE);
        self.code.store64(Reg::X17, Base::Gpr(Reg::X16), 8);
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
        let state_index = self.intern_recovery(RecoveryState {
            registers,
            sp: ValueLocation::MappedSp,
            tpidr: ValueLocation::Image(crate::abi::TPIDR_OFFSET as u32),
            vector_spills: Vec::new(),
        });
        self.recipes.push(FaultRecipe {
            start: start as u32,
            end: self.code.offset() as u32,
            guest_pc: source,
            state_index,
            write: false,
            instruction_fetch: true,
            fetch_target: target,
        });
    }
    fn branch(&mut self, instruction: &Decoded, branch: Branch, continuation: Option<Label>) {
        let next = GuestPc(instruction.pc + 4);
        match branch {
            Branch::Direct { target, link } => {
                if link {
                    self.aliases.leave(&mut self.code);
                    self.enter_call(next, continuation);
                    self.code.mov(Reg::LR, Reg::X17);
                    if self.tier == CodeTier::Profiling {
                        self.sample(RuntimeSymbol::ProfileCounter, Some(GuestPc(target)));
                    }
                    self.exit_direct(GuestPc(target));
                } else {
                    self.direct(GuestPc(target));
                }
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
            } => self.indirect(reg, link, next, returning, continuation),
        }
    }
}
