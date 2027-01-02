//! 主指令流循环发射、循环头对齐与尾部落空处理。

use super::*;

impl Compiler {
    pub(super) fn control_targets(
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

    pub(super) fn emit_instructions(
        &mut self,
        instructions: &[Instruction],
        entry_pc: u64,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        fast_forwards: &[(usize, u64)],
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
                }
                | Operation::X86(X86Operation::Loop { target, .. })
                    if target <= instruction.pc =>
                {
                    Some(target)
                }
                _ => None,
            })
            .collect();
        let mut next_pc = instructions.first().map_or(entry_pc, |first| first.pc);
        // 紧邻融合比较的消费者被打断时直接回退到比较 PC；非紧邻融合比较与带目的生产者
        // 通过 `recovery_base` 覆盖中间指令直到消费者提交。两种情况下 x19–x22 不变。
        let mut fused_compare_pc: Option<u64> = None;
        let mut fused_until: Option<usize> = None;
        let mut fused_zero_branch: Option<(usize, u8, bool, bool)> = None;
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
                self.shadow_hoist(position, instruction.pc);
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
            let pc = fused_compare_pc.unwrap_or(instruction.pc);
            self.current_pc = instruction.pc;
            self.checkpoint(Pc::Guest(pc), 0, false);
            if fused_until.is_none()
                && self.recovery_base_id == 0
                && let Ok(found) = fast_forwards.binary_search_by_key(&position, |&(pos, _)| pos)
            {
                self.emit_x64_fast_forward_guard(instruction.pc, fast_forwards[found].1);
            }
            if fused_until.is_none()
                && self.recovery_base_id == 0
                && let Some(end) = self.try_emit_x87_cached_run(
                    instructions,
                    position,
                    dead_flags,
                    fused_flags,
                    fast_forwards,
                )?
            {
                skip = end - position - 1;
                next_pc = instructions[end - 1].next_pc_for(self.isa);
                continue;
            }
            self.shadow_load(position);
            if self.isa == Isa::A64
                && let Some(plt) = Self::a64_plt(instructions, position)
                && !self.is_soft_mmu(instructions[position + 1].pc)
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
                self.x64_emit_fused_producer(
                    instructions,
                    position,
                    consumer_pos,
                    &mut fused_compare_pc,
                    &mut fused_until,
                    &mut fused_zero_branch,
                )?;
                next_pc = instruction.next_pc_for(self.isa);
                continue;
            }
            let x86_atomic =
                self.isa.is_x86_family() && Self::needs_atomic_exclusion(&instruction.operation);
            let a64_atomic = self.isa == Isa::A64
                && self.is_soft_mmu(instruction.pc)
                && matches!(
                    instruction.operation,
                    Operation::CompareSwap { width, .. } | Operation::AtomicRmw { width, .. }
                        if width != Width::Byte
                );
            if x86_atomic {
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
            } else if a64_atomic {
                self.atomic_resume_at(instruction.pc, None);
            }
            self.x64_flags_dead = dead_flags.get(position).copied().unwrap_or(false);
            if self.isa.is_x86_family() && !self.x64_flags_dead {
                self.x64_publish_deferred(&instruction.operation);
            }
            self.a64_reuse_base = self.a64_mapped_base.take();
            if let Some((target_pos, reg, wide, nonzero)) = fused_zero_branch
                && target_pos == position
            {
                fused_zero_branch = None;
                self.x64_emit_zero_branch(instruction, reg, wide, nonzero)?;
            } else {
                self.emit(instruction)?;
            }
            self.a64_reuse_base = None;
            self.x64_flags_dead = false;
            if self.isa.is_x86_family() {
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
                    fused_compare_pc = None;
                    self.recovery_base = Layout::default();
                    self.recovery_base_id = 0;
                    self.known_flags = None;
                }
            }
            if x86_atomic {
                self.x64_atomic_complete(instruction)?;
                self.atomic_resume_at(instruction.next_pc_for(self.isa), None);
            } else if a64_atomic {
                self.a64_atomic_complete(instruction)?;
                self.atomic_resume_at(instruction.next_pc(), None);
            }
            next_pc = instruction.next_pc_for(self.isa);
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

    pub(super) fn fallthrough(&mut self, pc: u64) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(pc), 0, false);
        if let Some(label) = self.labels.get(&pc).copied() {
            dynasm!(self.code; .arch aarch64; b =>label);
        } else {
            self.exit(ExitKind::Fallthrough, Value::Immediate(pc), 0)?;
        }
        Ok(())
    }

    pub(super) fn emit_x86_guarded_shadow_bodies(
        &mut self,
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        fast_forwards: &[(usize, u64)],
    ) -> Result<(), CompileError> {
        let slow_labels: Labels = targets
            .iter()
            .copied()
            .chain(self.shadows.guarded_pcs(instructions))
            .map(|pc| (pc, self.code.new_dynamic_label()))
            .collect();
        let entry_recovery = (self.recovery_base.clone(), self.recovery_base_id);
        self.x86_slow_labels = slow_labels.clone();
        let fast_next = self.emit_instructions(
            instructions,
            entry_pc,
            dead_flags,
            fused_flags,
            fast_forwards,
        )?;
        self.emit_block_fallthrough(instructions, fast_next)?;
        self.finish_x87_slow_runs(instructions, dead_flags)?;

        let fast_shadows = std::mem::take(&mut self.shadows);
        self.x86_slow_labels.clear();
        self.x87_cache_enabled = false;
        self.reset_slow_body(slow_labels, entry_recovery, entry_pc);
        let slow_next = self.emit_instructions(
            instructions,
            entry_pc,
            dead_flags,
            fused_flags,
            fast_forwards,
        )?;
        self.emit_block_fallthrough(instructions, slow_next)?;
        self.x87_cache_enabled = true;
        self.shadows = fast_shadows;
        Ok(())
    }

    pub(super) fn emit_soft_mmu_split_bodies(
        &mut self,
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        fast_forwards: &[(usize, u64)],
        fast_path: &memory::SoftMmuFastPath,
    ) -> Result<(), CompileError> {
        let slow_entry = self.code.new_dynamic_label();
        let slow_labels: Labels = targets
            .iter()
            .map(|&pc| (pc, self.code.new_dynamic_label()))
            .collect();
        self.emit_soft_mmu_entry_guard(entry_pc, fast_path, slow_entry)?;
        let entry_recovery = (self.recovery_base.clone(), self.recovery_base_id);

        self.soft_mmu.enter_fast_body(fast_path);
        let fast_next = self.emit_instructions(
            instructions,
            entry_pc,
            dead_flags,
            fused_flags,
            fast_forwards,
        )?;
        self.emit_block_fallthrough(instructions, fast_next)?;
        self.finish_x87_slow_runs(instructions, dead_flags)?;

        self.soft_mmu.enter_slow_body();
        self.reset_slow_body(slow_labels, entry_recovery, entry_pc);
        self.code.dynamic_label(slow_entry);
        let slow_next = self.emit_instructions(
            instructions,
            entry_pc,
            dead_flags,
            fused_flags,
            fast_forwards,
        )?;
        self.emit_block_fallthrough(instructions, slow_next)?;
        self.finish_x87_slow_runs(instructions, dead_flags)?;
        Ok(())
    }

    fn reset_slow_body(
        &mut self,
        slow_labels: Labels,
        entry_recovery: (Layout, u32),
        entry_pc: u64,
    ) {
        self.labels = slow_labels;
        self.recovery_base = entry_recovery.0;
        self.recovery_base_id = entry_recovery.1;
        self.known_flags = None;
        self.known_plain_rotate = false;
        self.known_shift = None;
        self.known_preserved_carry = false;
        self.x64_deferred_dirty = true;
        self.x64_flags_dead = false;
        self.a64_reuse_base = None;
        self.a64_mapped_base = None;
        self.mmx_pc = None;
        self.vector_state = vector::upper::VectorState::default();
        self.checkpoint(Pc::Guest(entry_pc), 0, false);
    }

    pub(super) fn emit_block_fallthrough(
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
