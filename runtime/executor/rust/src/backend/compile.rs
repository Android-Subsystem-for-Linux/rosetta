//! 直接消费唯一已译码输入，建立真实标签、代码与恢复布局。
mod body;
mod plt;
mod record;

use super::*;
use crate::state::Frame;

/// 单次布局发射共享的只读编译输入。
#[derive(Clone, Copy)]
struct AssembleInput<'a> {
    source: &'a Source,
    entry_pc: u64,
    instructions: &'a [Instruction],
    targets: &'a BTreeSet<u64>,
    continuations: &'a [u64],
    dead_flags: &'a [bool],
    fused_flags: &'a [Option<usize>],
    tso_unaligned: Option<&'a BTreeSet<u64>>,
}

impl Compiler {
    pub fn compile(source: Source, target: Target) -> Result<Artifact, CompileError> {
        Self::compile_with(source, target, SoftMmuMode::Direct)
    }

    pub fn compile_with(
        source: Source,
        target: Target,
        mode: SoftMmuMode<'_>,
    ) -> Result<Artifact, CompileError> {
        Self::compile_with_tso(source, target, mode, None)
    }

    pub fn compile_with_tso(
        source: Source,
        target: Target,
        mode: SoftMmuMode<'_>,
        tso_unaligned: Option<&BTreeSet<u64>>,
    ) -> Result<Artifact, CompileError> {
        Self::compile_block_with_tso(
            frontend::Block::linear(source, target.guest_a64())?,
            target,
            mode,
            tso_unaligned,
        )
    }

    /// 消费前端唯一一次译码的区域，入口可以位于来源中部或重叠指令流中。
    pub fn compile_block(block: frontend::Block, target: Target) -> Result<Artifact, CompileError> {
        Self::compile_block_with(block, target, SoftMmuMode::Direct)
    }

    /// 按显式非对齐 TSO 降级集合直接发射区域（用于直接执行收到 `Stop::TsoUnaligned` 后重试）。
    pub fn compile_block_tso(
        block: frontend::Block,
        target: Target,
        tso_unaligned: Option<&BTreeSet<u64>>,
    ) -> Result<Artifact, CompileError> {
        Self::compile_block_with_tso(block, target, SoftMmuMode::Direct, tso_unaligned)
    }

    /// 按显式 Soft-MMU 编译模式发射区域（4 KiB / Uniform 传入 `SoftMmuMode::Direct`）。
    pub fn compile_block_with(
        block: frontend::Block,
        target: Target,
        mode: SoftMmuMode<'_>,
    ) -> Result<Artifact, CompileError> {
        Self::compile_block_with_tso(block, target, mode, None)
    }

    /// 按显式 Soft-MMU 与非对齐 TSO 降级集合发射区域（两者正交，互不污染去优化路径）。
    pub fn compile_block_with_tso(
        block: frontend::Block,
        target: Target,
        mode: SoftMmuMode<'_>,
        tso_unaligned: Option<&BTreeSet<u64>>,
    ) -> Result<Artifact, CompileError> {
        let has_soft_mmu = !mode.is_direct();
        let (source, entry_pc, instructions, deferred, continuations) = block.into_parts();
        if source.isa() == Isa::X64 && target.x64_address_width().is_none() {
            return Err(CompileError::Unsupported(
                "x64 target has no linear address width",
            ));
        }
        let mut aliases = aliases::Aliases::plan(&instructions, source.isa())?;
        let has_a64_exclusive = source.isa() == Isa::A64 && aliases.is_exclusive();
        let targets = Self::control_targets(source.isa(), &instructions, entry_pc, &continuations);
        let a64_exclusive = if source.isa() == Isa::A64 {
            Self::plan_a64_exclusive_soft_mmu(&instructions, entry_pc, &targets, mode, &mut aliases)
        } else {
            memory::A64ExclusiveSoftMmu::None
        };
        let mut entries = vec![entry_pc];
        entries.extend_from_slice(&continuations);
        let mut needs_atomic_sync = a64_exclusive == memory::A64ExclusiveSoftMmu::AtomicSync;
        if source.isa().is_x86_family() {
            for instruction in &instructions {
                if Self::needs_atomic_exclusion(&instruction.operation) {
                    needs_atomic_sync = true;
                    entries.extend([instruction.pc, instruction.next_pc_for(source.isa())]);
                }
            }
        } else if source.isa() == Isa::A64 && has_soft_mmu {
            let mut a64_atomic_ops = false;
            for instruction in &instructions {
                if Self::a64_needs_atomic_exclusion(&instruction.operation, instruction.pc, mode) {
                    a64_atomic_ops = true;
                    needs_atomic_sync = true;
                    entries.extend([instruction.pc, instruction.next_pc()]);
                }
            }
            if a64_atomic_ops && !aliases.is_exclusive() {
                aliases = aliases::Aliases::default();
            }
        }
        let chainable = !aliases.is_exclusive() && !mode.is_single_step() && deferred.is_empty();
        let (dead_flags, fused_flags) = if source.isa().is_x86_family() {
            Self::x64_flag_plan(source.isa(), &instructions, &targets, target.x64_fast_nan())
        } else {
            (Vec::new(), Vec::new())
        };
        // Soft-MMU 模式下禁用地址基址影子（避免把宿主映射基址带入需要逻辑 guest_ea 的路径，
        // 同时释放 x29/x30 供 x64 字符串与旋转指令避让 x16/x17）。
        let shadows = if has_soft_mmu {
            shadow::Shadows::default()
        } else {
            shadow::Shadows::plan(
                source.isa(),
                &instructions,
                &entries,
                &targets,
                &continuations,
                &aliases,
                &dead_flags,
                &fused_flags,
                target,
                true,
            )
        };
        let fallback_aliases = (!shadows.is_empty()).then(|| aliases.clone());
        if source.isa() == Isa::A64 && !shadows.is_empty() {
            aliases.claim_saved_gprs(shadows.carriers());
        }
        let x64_features = Self::x64_features(source.isa(), &instructions);
        let owned_mode = memory::OwnedSoftMmuMode::from_mode(mode);
        let fast_path = Self::plan_soft_mmu_fast_path(
            source.isa(),
            &instructions,
            entry_pc,
            &targets,
            &continuations,
            mode,
            has_a64_exclusive,
            needs_atomic_sync,
            source.execution_entry().is_some(),
            &mut aliases,
        );
        let try_emit = |source: Source,
                        deferred: Vec<u64>,
                        aliases: aliases::Aliases,
                        shadows: &shadow::Shadows|
         -> Result<(Artifact, shadow::Shadows), CompileError> {
            let input = AssembleInput {
                source: &source,
                entry_pc,
                instructions: &instructions,
                targets: &targets,
                continuations: &continuations,
                dead_flags: &dead_flags,
                fused_flags: &fused_flags,
                tso_unaligned,
            };
            let compiler = Self::assemble_fitting(
                input,
                target,
                aliases,
                chainable,
                shadows,
                &owned_mode,
                a64_exclusive,
                &fast_path,
            )?;
            let verified = compiler.shadows.clone();
            let artifact = compiler.into_artifact(
                source,
                target,
                entry_pc,
                instructions.len(),
                deferred,
                x64_features,
                has_soft_mmu,
                has_a64_exclusive,
                needs_atomic_sync,
            )?;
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
                &targets,
                &continuations,
                &base_aliases,
                &dead_flags,
                &fused_flags,
                target,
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
    fn assemble_fitting(
        input: AssembleInput<'_>,
        target: Target,
        aliases: aliases::Aliases,
        chainable: bool,
        shadows: &shadow::Shadows,
        mode: &memory::OwnedSoftMmuMode,
        a64_exclusive: memory::A64ExclusiveSoftMmu,
        fast_path: &memory::SoftMmuFastPath,
    ) -> Result<Self, CompileError> {
        let assemble = |aliases, layout| {
            Self::assemble(
                input,
                target,
                aliases,
                layout,
                chainable,
                shadows.clone(),
                mode.clone(),
                a64_exclusive,
                fast_path,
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
        isa: Isa,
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
                ) || continuations
                    .binary_search(&instruction.next_pc_for(isa))
                    .is_ok())
                    && contains(&target) =>
                {
                    Some(target)
                }
                Operation::X86(X86Operation::Loop { target, .. }) if contains(&target) => {
                    Some(target)
                }
                _ => None,
            })
            .collect();
        targets.extend(continuations.iter().copied());
        for pair in instructions.windows(2) {
            let next = pair[0].next_pc_for(isa);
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
        x64_features: u8,
        has_soft_mmu: bool,
        has_a64_exclusive: bool,
        needs_atomic_sync: bool,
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
        let rebase_safe = self.rebase_safe
            && !has_soft_mmu
            && self.tso_unaligned.is_empty()
            && source.execution_entry().is_none();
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
            x64_features,
            has_soft_mmu,
            has_a64_exclusive,
            needs_atomic_sync,
        })
    }

    fn assemble(
        input: AssembleInput<'_>,
        target: Target,
        aliases: aliases::Aliases,
        branch_layout: control::BranchLayout,
        chainable: bool,
        shadows: shadow::Shadows,
        mode: memory::OwnedSoftMmuMode,
        a64_exclusive: memory::A64ExclusiveSoftMmu,
        fast_path: &memory::SoftMmuFastPath,
    ) -> Result<Self, CompileError> {
        let AssembleInput {
            source,
            entry_pc,
            instructions,
            targets,
            continuations,
            dead_flags,
            fused_flags,
            tso_unaligned,
        } = input;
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
        let native = chainable.then(|| control::NativeLabels::new(&mut code, source.isa()));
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
            x64_tso: target.x64_tso(),
            x64_avx_enabled: target.x64_avx_enabled(),
            native_lse: target.native().lse(),
            native_aes: target.native().aes(),
            native_pmull: target.native().pmull(),
            native_crc: target.native().crc(),
            native_lrcpc: target.native().lrcpc(),
            native_lrcpc2: target.native().lrcpc2(),
            native_lrcpc3: target.native().lrcpc3(),
            tso_unaligned: tso_unaligned.cloned().unwrap_or_default(),
            current_pc: entry_pc,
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
            x87_fault_dispatches: Vec::new(),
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
            soft_mmu: memory::SoftMmuState::new(mode, a64_exclusive),
        };
        if let Some(native) = &compiler.native {
            compiler.code.dynamic_label(native.entry);
        }
        if a64_exclusive == memory::A64ExclusiveSoftMmu::AtomicSync {
            compiler.atomic_resume_at(entry_pc, None);
        }
        compiler.enter_aliases(entry_pc)?;
        if a64_exclusive == memory::A64ExclusiveSoftMmu::AtomicSync {
            compiler.emit_a64_atomic_sync_entry(entry_pc)?;
        }
        if let Some(binding) = source.execution_entry()
            && matches!(
                binding.entry,
                crate::execution::ExecutionEntry::Enter
                    | crate::execution::ExecutionEntry::Call
                    | crate::execution::ExecutionEntry::EnterPacked
            )
        {
            // 进入时并入 Frame.execution，见 Frame::begin_execution。
            compiler.constant(16, binding.return_address());
            compiler.store64(16, Frame::EXECUTION_BINDING);
            compiler.constant(16, binding.bridge_cache);
            compiler.store64(16, Frame::EXECUTION_BINDING + 8);
        }
        if matches!(fast_path, memory::SoftMmuFastPath::None) {
            let next_pc =
                compiler.emit_instructions(instructions, entry_pc, dead_flags, fused_flags)?;
            compiler.emit_block_fallthrough(instructions, next_pc)?;
        } else {
            let slow_entry = compiler.code.new_dynamic_label();
            let slow_labels: Labels = targets
                .iter()
                .map(|&pc| (pc, compiler.code.new_dynamic_label()))
                .collect();
            compiler.emit_soft_mmu_entry_guard(entry_pc, fast_path, slow_entry)?;
            let entry_recovery = (compiler.recovery_base.clone(), compiler.recovery_base_id);

            compiler.soft_mmu.enter_fast_body(fast_path);
            let fast_next =
                compiler.emit_instructions(instructions, entry_pc, dead_flags, fused_flags)?;
            compiler.emit_block_fallthrough(instructions, fast_next)?;

            compiler.soft_mmu.enter_slow_body();
            compiler.labels = slow_labels;
            compiler.recovery_base = entry_recovery.0;
            compiler.recovery_base_id = entry_recovery.1;
            compiler.known_flags = None;
            compiler.known_plain_rotate = false;
            compiler.known_shift = None;
            compiler.known_preserved_carry = false;
            compiler.x64_deferred_dirty = true;
            compiler.x64_flags_dead = false;
            compiler.a64_reuse_base = None;
            compiler.a64_mapped_base = None;
            compiler.mmx_pc = None;
            compiler.vector_state = vector::upper::VectorState::default();
            compiler.checkpoint(Pc::Guest(entry_pc), 0, false);
            compiler.code.dynamic_label(slow_entry);
            let slow_next =
                compiler.emit_instructions(instructions, entry_pc, dead_flags, fused_flags)?;
            compiler.emit_block_fallthrough(instructions, slow_next)?;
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
        compiler.finish_soft_mmu_stubs()?;
        compiler.finish_cold_exits();
        compiler.finish_exit_stubs();
        compiler.finish_native();
        compiler.flush();
        compiler.finish_exit_slots();
        compiler.finish_literals();
        Ok(compiler)
    }

    fn emit_block_fallthrough(
        &mut self,
        instructions: &[Instruction],
        next_pc: u64,
    ) -> Result<(), CompileError> {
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
            self.fallthrough(next_pc)?;
        }
        Ok(())
    }
}
