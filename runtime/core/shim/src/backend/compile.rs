//! 直接消费唯一已译码输入，建立真实标签、代码与恢复布局。
mod plt;
mod record;

use super::*;
use crate::state::Frame;

impl Compiler {
    pub fn compile(source: Source, target: Target) -> Result<Artifact, CompileError> {
        Self::compile_block(frontend::Block::linear(source, target.guest_a64())?, target)
    }

    /// 消费前端唯一一次译码的区域，入口可以位于来源中部或重叠指令流中。
    pub fn compile_block(block: frontend::Block, target: Target) -> Result<Artifact, CompileError> {
        let (source, entry_pc, instructions, deferred, continuations) = block.into_parts();
        if source.isa() == Isa::X64 && target.x64_address_width().is_none() {
            return Err(CompileError::Unsupported(
                "x64 target has no linear address width",
            ));
        }
        let mut aliases = aliases::Aliases::plan(&instructions, source.isa())?;
        let chainable = !aliases.is_exclusive() && deferred.is_empty();
        let targets = Self::control_targets(&instructions, entry_pc, &continuations);
        let mut entries = vec![entry_pc];
        entries.extend_from_slice(&continuations);
        if source.isa() == Isa::X64 {
            for instruction in &instructions {
                if Self::needs_atomic_exclusion(&instruction.operation) {
                    entries.extend([instruction.pc, instruction.next_pc()]);
                }
            }
        }
        let (dead_flags, fused_flags) = if source.isa() == Isa::X64 {
            Self::x64_flag_plan(&instructions, &targets)
        } else {
            (Vec::new(), Vec::new())
        };
        let shadows = shadow::Shadows::plan(
            source.isa(),
            &instructions,
            &entries,
            &continuations,
            &aliases,
            &dead_flags,
            &fused_flags,
            true,
        );
        let fallback_aliases = (!shadows.is_empty()).then(|| aliases.clone());
        if source.isa() == Isa::A64 && !shadows.is_empty() {
            aliases.claim_saved_gprs(shadows.carriers());
        }
        let try_emit = |source: Source,
                        deferred: Vec<u64>,
                        aliases: aliases::Aliases,
                        shadows: &shadow::Shadows|
         -> Result<(Artifact, shadow::Shadows), CompileError> {
            let input = (
                &source,
                entry_pc,
                &instructions[..],
                &targets,
                &continuations[..],
                &dead_flags[..],
                &fused_flags[..],
            );
            let compiler = Self::assemble_fitting(input, target, aliases, chainable, shadows)?;
            let verified = compiler.shadows.clone();
            let artifact =
                compiler.into_artifact(source, target, entry_pc, instructions.len(), deferred)?;
            Ok((artifact, verified))
        };
        let (artifact, verified) = try_emit(source, deferred, aliases, &shadows)?;
        if verified.is_empty() || verified.verify(artifact.code(), &artifact.native_entries()) {
            return Ok(artifact);
        }
        let Artifact {
            mut source,
            mut deferred,
            ..
        } = artifact;
        // 若 x64 4 槽共享影子未通过机器码必达核对，先降级到仅保留 x29/x30 两槽重发。
        if verified.has_shared() {
            let base_aliases = fallback_aliases.clone().unwrap_or_default();
            let preserved = shadow::Shadows::plan(
                source.isa(),
                &instructions,
                &entries,
                &continuations,
                &base_aliases,
                &dead_flags,
                &fused_flags,
                false,
            );
            if !preserved.is_empty() {
                let (artifact, verified) = try_emit(source, deferred, base_aliases, &preserved)?;
                if verified.verify(artifact.code(), &artifact.native_entries()) {
                    return Ok(artifact);
                }
                source = artifact.source;
                deferred = artifact.deferred;
            }
        }
        // 机器码上某个读取点的影子仍可能过期：去掉全部影子及其占位载体后重新发射。
        let aliases = fallback_aliases.unwrap_or_default().without_saved_gprs();
        Ok(try_emit(source, deferred, aliases, &shadow::Shadows::default())?.0)
    }

    /// 先按短分支发射；放不下时按全长、再按实际需要的长分支重发。
    #[expect(
        clippy::type_complexity,
        reason = "打包单次编译只读输入引用以避免重复传参"
    )]
    fn assemble_fitting(
        (source, entry_pc, instructions, targets, continuations, dead_flags, fused_flags): (
            &Source,
            u64,
            &[Instruction],
            &BTreeSet<u64>,
            &[u64],
            &[bool],
            &[Option<usize>],
        ),
        target: Target,
        aliases: aliases::Aliases,
        chainable: bool,
        shadows: &shadow::Shadows,
    ) -> Result<Self, CompileError> {
        let assemble = |aliases, layout| {
            Self::assemble(
                source,
                target,
                entry_pc,
                instructions,
                targets,
                continuations,
                dead_flags,
                fused_flags,
                aliases,
                layout,
                chainable,
                shadows.clone(),
            )
        };
        let mut compiler = assemble(aliases, control::BranchLayout::Short)?;
        if !compiler.branches_fit()? {
            let aliases = std::mem::take(&mut compiler.aliases);
            // 丢弃上一遍的字节/恢复记录后再发射，不叠加两份产物的峰值占用。
            drop(compiler);
            compiler = assemble(aliases, control::BranchLayout::Long)?;
            // 按全长布局找出必须用长形的分支。循环头的对齐填充随前面的字节数变化，
            // 缩短其他分支可能拉长跨过填充的距离，仍越界时退回全长布局；至多四次发射。
            let long = compiler.required_long_branches()?;
            if long.len() < compiler.branch_sites.len() {
                let mut aliases = std::mem::take(&mut compiler.aliases);
                drop(compiler);
                compiler = assemble(aliases, control::BranchLayout::Compact(long))?;
                if !compiler.branches_fit()? {
                    aliases = std::mem::take(&mut compiler.aliases);
                    drop(compiler);
                    compiler = assemble(aliases, control::BranchLayout::Long)?;
                }
            }
        }
        Ok(compiler)
    }

    fn control_targets(
        instructions: &[Instruction],
        entry_pc: u64,
        continuations: &[u64],
    ) -> BTreeSet<u64> {
        // 按 PC 查找时只走紧凑的 PC 表，不跨 Instruction 的大跨度。
        let pcs: Vec<u64> = instructions
            .iter()
            .map(|instruction| instruction.pc)
            .collect();
        let contains = |pc: &u64| pcs.binary_search(pc).is_ok();
        let mut targets: BTreeSet<_> = instructions
            .iter()
            .filter_map(|instruction| match instruction.operation {
                Operation::Exit {
                    kind: ExitKind::Jump | ExitKind::Call,
                    target: Value::Immediate(target),
                    ..
                } if (matches!(
                    instruction.operation,
                    Operation::Exit {
                        kind: ExitKind::Jump,
                        ..
                    }
                ) || continuations.binary_search(&instruction.next_pc()).is_ok())
                    && contains(&target) =>
                {
                    Some(target)
                }
                _ => None,
            })
            .collect();
        targets.extend(continuations.iter().copied());
        for pair in instructions.windows(2) {
            let next = pair[0].next_pc();
            if next != pair[1].pc && contains(&next) {
                targets.insert(next);
            }
        }
        if instructions
            .first()
            .is_some_and(|first| first.pc != entry_pc)
        {
            targets.insert(entry_pc);
        }
        targets
    }

    fn into_artifact(
        self,
        source: Source,
        target: Target,
        entry_pc: u64,
        instruction_count: usize,
        deferred: Vec<u64>,
    ) -> Result<Artifact, CompileError> {
        let chain_offset = self.chain_offset()?;
        let atomic_resumes = self.atomic_resume_offsets()?;
        let exit_slots = self.exit_slot_offsets()?;
        let mut layouts: Vec<_> = self.layouts.into_iter().collect();
        layouts.sort_unstable_by_key(|(_, index)| *index);
        let layouts = layouts.into_iter().map(|(layout, _)| layout).collect();
        let code = self
            .code
            .finalize()
            .map_err(|e| CompileError::Relocation(e.to_string()))?;
        let rebase_safe = self.rebase_safe && source.execution_entry().is_none();
        Ok(Artifact {
            source,
            entry: entry_pc,
            deferred,
            target,
            code,
            points: self.points,
            instruction_count,
            layouts,
            chain_offset,
            atomic_resumes,
            rebase_safe,
            guest_pc_relocations: self.guest_pc_relocations,
            exit_slots,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each layout pass consumes the same source, CFG labels, return continuations and alias plan"
    )]
    fn assemble(
        source: &Source,
        target: Target,
        entry_pc: u64,
        instructions: &[Instruction],
        targets: &BTreeSet<u64>,
        continuations: &[u64],
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        aliases: aliases::Aliases,
        branch_layout: control::BranchLayout,
        chainable: bool,
        shadows: shadow::Shadows,
    ) -> Result<Self, CompileError> {
        // 按指令数预留，避免逐条发射时反复扩容；不足时仍按需增长。
        let count = instructions.len();
        let mut code = VecAssembler::new_with_capacity(
            0,
            count * 64 + 256,
            0,
            0,
            count * 2 + 16,
            0,
            count * 2 + 16,
        );
        let stop = code.new_dynamic_label();
        let native = chainable.then(|| control::NativeLabels::new(&mut code));
        let labels: Labels = targets
            .iter()
            .map(|&pc| (pc, code.new_dynamic_label()))
            .collect();
        let local_returns = control::ReturnLabels::new(continuations, &labels, &mut code);
        let mut compiler = Self {
            code,
            labels,
            local_returns,
            atomic_resumes: BTreeMap::new(),
            points: Vec::with_capacity(count * 2),
            isa: source.isa(),
            x64_address_width: target.x64_address_width(),
            x64_fast_nan: target.x64_fast_nan(),
            x64_fast_round: target.x64_fast_round(),
            native_lse: target.native().lse(),
            native_aes: target.native().aes(),
            native_pmull: target.native().pmull(),
            native_crc: target.native().crc(),
            mmx_pc: None,
            stop,
            native,
            known_flags: None,
            known_plain_rotate: false,
            known_shift: None,
            known_preserved_carry: false,
            x64_deferred_dirty: true,
            x64_flags_dead: false,
            deferred_conditions: Vec::new(),
            minmax_nans: Vec::new(),
            layouts: {
                let mut layouts = HashMap::with_capacity_and_hasher(
                    instructions.len(),
                    foldhash::fast::FixedState::default(),
                );
                layouts.insert(Layout::default(), 0);
                layouts
            },
            active_pc: Pc::Guest(entry_pc),
            active_layout: 0,
            active_memory: false,
            active_clear_vectors: 0,
            active_start: 0,
            sp_faults: Vec::new(),
            x64_faults: Vec::new(),
            cold_exits: Vec::new(),
            far_exits: Vec::new(),
            branch_sites: Vec::new(),
            branch_layout,
            aliases,
            vector_state: vector::upper::VectorState::default(),
            recovery_base: Layout::default(),
            recovery_base_id: 0,
            rebase_safe: true,
            guest_pc_relocations: Vec::new(),
            exit_slots: Vec::new(),
            literals: Vec::new(),
            reads: source.reads().clone(),
            shadows,
            a64_reuse_base: None,
            a64_mapped_base: None,
        };
        if let Some(native) = &compiler.native {
            compiler.code.dynamic_label(native.entry);
        }
        compiler.enter_aliases(entry_pc)?;
        if let Some(binding) = source.execution_entry()
            && matches!(
                binding.entry,
                crate::execution::ExecutionEntry::Enter | crate::execution::ExecutionEntry::Call
            )
        {
            // 进入时并入 Frame.execution，见 Frame::begin_execution。
            compiler.constant(16, binding.return_address());
            compiler.store64(16, Frame::EXECUTION_BINDING);
            compiler.constant(16, binding.bridge_cache);
            compiler.store64(16, Frame::EXECUTION_BINDING + 8);
        }
        let next_pc =
            compiler.emit_instructions(instructions, entry_pc, dead_flags, fused_flags)?;
        if instructions.last().is_none_or(|instruction| {
            !matches!(
                instruction.operation,
                Operation::Exit {
                    kind: ExitKind::Jump | ExitKind::Return,
                    condition: None,
                    ..
                } | Operation::X64Return { .. }
                    | Operation::X64Jump { .. }
            )
        }) {
            compiler.fallthrough(next_pc)?;
        }
        for (label, pc, length) in std::mem::take(&mut compiler.sp_faults) {
            compiler.checkpoint(Pc::Guest(pc), 0, false);
            compiler.code.dynamic_label(label);
            compiler.exit(ExitKind::StackAlignment, Value::Immediate(pc), length)?;
        }
        compiler.finish_far_exits()?;
        compiler.finish_returns();
        compiler.finish_atomic_resumes()?;
        compiler.finish_x64_conditions();
        compiler.finish_minmax_nans()?;
        compiler.finish_x64_faults()?;
        compiler.finish_cold_exits();
        compiler.finish_exit_stubs();
        compiler.finish_native();
        compiler.flush();
        compiler.finish_exit_slots();
        compiler.finish_literals();
        Ok(compiler)
    }

    fn emit_instructions(
        &mut self,
        instructions: &[Instruction],
        entry_pc: u64,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
    ) -> Result<u64, CompileError> {
        if instructions
            .first()
            .is_some_and(|first| first.pc != entry_pc)
        {
            let label = self.labels[&entry_pc];
            dynasm!(self.code; .arch aarch64; b =>label);
        }
        // 区域内向后转移的目标是循环头。
        let loop_heads: BTreeSet<u64> = instructions
            .iter()
            .filter_map(|instruction| match instruction.operation {
                Operation::Exit {
                    kind: ExitKind::Jump,
                    target: Value::Immediate(target),
                    ..
                } if target <= instruction.pc => Some(target),
                _ => None,
            })
            .collect();
        let mut next_pc = instructions.first().map_or(entry_pc, |first| first.pc);
        // 紧邻融合比较的消费者被打断时直接回退到比较 PC；非紧邻融合比较与带目的生产者
        // 通过 `recovery_base` 覆盖中间指令直到消费者提交。两种情况下 x19–x22 不变。
        let mut fused_compare_pc: Option<u64> = None;
        let mut fused_until: Option<usize> = None;
        // PLT 入口一次发射前三条，跳过其后两条再照常发射 BR。
        let mut skip = 0;
        for (position, instruction) in instructions.iter().enumerate() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if instruction.pc != next_pc {
                self.a64_mapped_base = None;
                self.fallthrough(next_pc)?;
            }
            // 只为真实块内分支目标创建标签，不为每条普通指令建树节点。
            if let Some(label) = self.labels.get(&instruction.pc).copied() {
                if loop_heads.contains(&instruction.pc) {
                    self.align_loop_head(instruction.pc);
                }
                self.code.dynamic_label(label);
                self.a64_mapped_base = None;
                self.known_flags = None;
                self.known_plain_rotate = false;
                self.known_shift = None;
                self.known_preserved_carry = false;
                self.x64_deferred_dirty = true;
            }
            let pc = fused_compare_pc.take().unwrap_or(instruction.pc);
            self.checkpoint(Pc::Guest(pc), 0, false);
            self.shadow_load(position);
            if self.isa == Isa::A64
                && let Some(plt) = Self::a64_plt(instructions, position)
                && instructions[position + 1..position + 4]
                    .iter()
                    .all(|next| !self.labels.contains_key(&next.pc))
            {
                self.a64_mapped_base = None;
                let folded = self.a64_plt_emit(&instructions[position..position + 4], plt)?;
                skip = if folded { 3 } else { 2 };
                next_pc = instructions[position + skip].next_pc();
                continue;
            }
            if let Some(consumer_pos) = fused_flags.get(position).copied().flatten() {
                if Self::x64_nzcv_producer(&instruction.operation) {
                    let rebuilt = self.x64_produce_nzcv(instruction)?;
                    self.recovery_base = rebuilt;
                    self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
                    fused_until = Some(consumer_pos);
                } else if self.x64_compare_nzcv(instruction)? {
                    if consumer_pos == position + 1 {
                        fused_compare_pc = Some(instruction.pc);
                    } else {
                        self.recovery_base = Layout {
                            complete_binary: Some(Box::new(Self::x64_compare_completion(
                                &instruction.operation,
                            ))),
                            ..Layout::default()
                        };
                        self.recovery_base_id = self.raw_layout(self.recovery_base.clone());
                    }
                    fused_until = Some(consumer_pos);
                }
                next_pc = instruction.next_pc();
                continue;
            }
            let atomic =
                self.isa == Isa::X64 && Self::needs_atomic_exclusion(&instruction.operation);
            if atomic {
                let carry = match instruction.operation {
                    Operation::X64LockedCarry { .. }
                    | Operation::X64LockedUnary {
                        kind: UnaryKind::Inc | UnaryKind::Dec,
                        ..
                    } => match self.known_flags {
                        Some(KnownFlags::Arithmetic(kind)) => Some(kind),
                        _ => None,
                    },
                    _ => None,
                };
                self.atomic_resume_at(instruction.pc, carry);
            }
            self.x64_flags_dead = dead_flags.get(position).copied().unwrap_or(false);
            if self.isa == Isa::X64 && !self.x64_flags_dead {
                self.x64_publish_deferred(&instruction.operation);
            }
            self.a64_reuse_base = self.a64_mapped_base.take();
            self.emit(instruction)?;
            self.a64_reuse_base = None;
            self.x64_flags_dead = false;
            if self.isa == Isa::X64 {
                if !Self::x64_keeps_nzcv(&instruction.operation) {
                    self.known_flags = None;
                }
                let dead = dead_flags.get(position).copied().unwrap_or(false);
                if dead {
                    // 省略了记录写入：此前关于记录的直线优化都不再成立。
                    self.known_flags = None;
                    self.known_plain_rotate = false;
                    self.known_shift = None;
                    self.known_preserved_carry = false;
                }
                let keeps = Self::x64_keeps_deferred(&instruction.operation) || dead;
                if !matches!(&instruction.operation, Operation::X64Rotate { .. }) && !keeps {
                    self.known_plain_rotate = false;
                }
                if !matches!(&instruction.operation, Operation::X64Shift { .. }) && !keeps {
                    self.known_shift = None;
                }
                if !matches!(
                    &instruction.operation,
                    Operation::X64Unary {
                        kind: UnaryKind::Inc | UnaryKind::Dec,
                        ..
                    }
                ) && !keeps
                {
                    self.known_preserved_carry = false;
                }
                if !keeps {
                    self.x64_deferred_dirty = true;
                }
                if fused_until == Some(position) {
                    fused_until = None;
                    self.recovery_base = Layout::default();
                    self.recovery_base_id = 0;
                    self.known_flags = None;
                }
            }
            if atomic {
                self.x64_atomic_complete(instruction)?;
                self.atomic_resume_at(instruction.next_pc(), None);
            }
            next_pc = instruction.next_pc();
        }
        Ok(next_pc)
    }

    /// 循环头对齐到 32 字节，最多填 16 字节 NOP（与 LLVM 对 Cortex-A76 一类核的
    /// 循环对齐相同）；产物起点按 64 字节发布，偏移对齐即地址对齐。NOP 属于循环头
    /// 的恢复点，被打断时从循环头重做。
    fn align_loop_head(&mut self, pc: u64) {
        // 切换恢复点可能先写出上一点的待提交状态，填充量按其后的偏移计算。
        self.checkpoint(Pc::Guest(pc), 0, false);
        let padding = self.code.offset().0.wrapping_neg() % 32;
        if padding <= 16 {
            for _ in 0..padding / 4 {
                self.code.push_u32(0xd503_201f); // NOP
            }
        }
    }

    fn fallthrough(&mut self, pc: u64) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(pc), 0, false);
        if let Some(label) = self.labels.get(&pc).copied() {
            dynasm!(self.code; .arch aarch64; b =>label);
        } else {
            self.exit(ExitKind::Fallthrough, Value::Immediate(pc), 0)?;
        }
        Ok(())
    }
}
