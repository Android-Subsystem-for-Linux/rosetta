//! 块内 x87 `f64` 寄存器缓存规划（`d20..d27`）与慢路径回退队列。
use super::{cache_sim::CacheSim, *};

/// 缓存段入口守卫未命中时跳转的冷路径：按常规 Phase 1 逐条发射原指令区间再合流。
pub(in crate::backend) struct X87SlowRun {
    label: DynamicLabel,
    done: DynamicLabel,
    start: usize,
    end: usize,
    next_pc: u64,
    hoisted_shadows: u8,
}

pub(super) struct X87RunPlan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) need_empty_mask: u8,
    pub(super) need_nonempty_mask: u8,
    pub(super) need_load_mask: u8,
    pub(super) hoisted_shadows: u8,
    pub(super) need_clean_deferred: bool,
}

const MAX_RUN_INSTRUCTIONS: usize = 256;

fn address_is_canonical(
    isa: Isa,
    width: Option<crate::target::X64AddressWidth>,
    address: Address,
    bytes: u16,
) -> bool {
    if isa != Isa::X64 {
        return true;
    }
    let Some((value, _)) = address.constant() else {
        return true;
    };
    let width = width.expect("validated x64 target");
    width.is_canonical(value) && width.is_canonical(value.wrapping_add(u64::from(bytes - 1)))
}

fn x87_source_cacheable(
    isa: Isa,
    width: Option<crate::target::X64AddressWidth>,
    source: X87Source,
    allow_constants: bool,
) -> bool {
    match source {
        X87Source::Stack(_) => true,
        X87Source::Constant(X87Constant::Zero | X87Constant::One) => allow_constants,
        X87Source::Memory {
            address,
            width: w @ (X87Width::Single | X87Width::Double),
        } => address_is_canonical(
            isa,
            width,
            address,
            if w == X87Width::Single { 4 } else { 8 },
        ),
        X87Source::IntegerMemory {
            address,
            width: w @ (Width::Half | Width::Word),
        } => address_is_canonical(isa, width, address, u16::from(w.bits() / 8)),
        _ => false,
    }
}

fn operand_is_canonical(
    isa: Isa,
    width: Option<crate::target::X64AddressWidth>,
    operand: Operand,
    bytes: u16,
) -> bool {
    match operand {
        Operand::Value(_) => true,
        Operand::Memory(address) => address_is_canonical(isa, width, address, bytes),
    }
}

fn is_cacheable_x87(
    isa: Isa,
    width: Option<crate::target::X64AddressWidth>,
    op: &Operation,
) -> bool {
    if matches!(
        op,
        Operation::X64FpStatus {
            destination: Some(Register::Gpr(0)),
            address: None,
        }
    ) {
        return true;
    }
    let Operation::X87(x87) = op else {
        return false;
    };
    match *x87 {
        X87Operation::Load { source } => x87_source_cacheable(isa, width, source, true),
        X87Operation::Store { destination, .. } => match destination {
            X87Destination::Stack(_) => true,
            X87Destination::Memory {
                address,
                width: w @ (X87Width::Single | X87Width::Double),
            } => address_is_canonical(
                isa,
                width,
                address,
                if w == X87Width::Single { 4 } else { 8 },
            ),
            X87Destination::Memory {
                width: X87Width::Extended,
                ..
            } => false,
        },
        X87Operation::StoreInteger {
            address,
            width: w @ (Width::Half | Width::Word),
            ..
        } => address_is_canonical(isa, width, address, u16::from(w.bits() / 8)),
        X87Operation::Binary { source, .. } => x87_source_cacheable(isa, width, source, false),
        X87Operation::Compare { other, .. } => {
            matches!(
                other,
                X87Source::Stack(_)
                    | X87Source::Constant(X87Constant::Zero)
                    | X87Source::Memory {
                        width: X87Width::Single | X87Width::Double,
                        ..
                    }
                    | X87Source::IntegerMemory {
                        width: Width::Half | Width::Word,
                        ..
                    }
            ) && x87_source_cacheable(isa, width, other, true)
        }
        X87Operation::SquareRoot
        | X87Operation::Exchange { .. }
        | X87Operation::Sign { .. }
        | X87Operation::Free { .. } => true,
        _ => false,
    }
}

/// 允许穿插在缓存段内的纯整数/标量访存指令：绝不触碰 `v20..v27`、`Frame.x87` 或 Helper 跳板。
fn is_cacheable_interleaved(
    isa: Isa,
    width: Option<crate::target::X64AddressWidth>,
    op: &Operation,
) -> bool {
    match *op {
        Operation::Nop
        | Operation::Pause
        | Operation::Move { .. }
        | Operation::Extend { .. }
        | Operation::Address { .. }
        | Operation::X64SignFill { .. }
        | Operation::X64Byteswap { .. } => true,
        Operation::Load {
            address: MemoryAddress::Offset(address),
            width: w,
            ..
        }
        | Operation::Store {
            address: MemoryAddress::Offset(address),
            width: w,
            ..
        } => address_is_canonical(isa, width, address, u16::from(w.bits() / 8)),
        Operation::Binary {
            left,
            right,
            width: w,
            ..
        } => {
            let bytes = u16::from(w.bits() / 8);
            operand_is_canonical(isa, width, left, bytes)
                && operand_is_canonical(isa, width, right, bytes)
        }
        Operation::X64Unary {
            destination,
            width: w,
            ..
        }
        | Operation::X64Shift {
            destination,
            width: w,
            ..
        }
        | Operation::X64Pop {
            destination,
            width: w,
        } => operand_is_canonical(isa, width, destination, u16::from(w.bits() / 8)),
        Operation::X64Push { source, width: w } => {
            operand_is_canonical(isa, width, source, u16::from(w.bits() / 8))
        }
        _ => false,
    }
}

impl Compiler {
    fn hoistable_guarded_shadows(
        &self,
        start_pc: u64,
        pos: usize,
        written_gprs: u32,
    ) -> Option<u8> {
        let guarded = self.shadows.guarded_load_at(pos);
        if guarded == 0 {
            return Some(0);
        }
        let blocked = (guarded & self.shadows.shared_mask()) != 0
            || !self.x86_slow_labels.contains_key(&start_pc)
            || (0..4).any(|k| {
                guarded & (1 << k) != 0
                    && self
                        .shadows
                        .slot_base(k)
                        .is_none_or(|b| written_gprs & (1 << b) != 0)
            });
        (!blocked).then_some(guarded)
    }

    fn plan_x87_run(
        &self,
        instructions: &[Instruction],
        start: usize,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        fast_forwards: &[(usize, u64)],
    ) -> Option<X87RunPlan> {
        if !self.isa.is_x86_family()
            || !self.x87_cache_enabled
            || !self.x64_fast_nan
            || self.x64_fast_round != crate::target::X64FastRound::Native
            || self.recovery_base_id != 0
            || self.is_soft_mmu(instructions[start].pc)
            || !is_cacheable_x87(
                self.isa,
                self.x64_address_width,
                &instructions[start].operation,
            )
        {
            return None;
        }
        let start_pc = instructions[start].pc;
        let mut sim = CacheSim::new();
        let mut best_sim = sim.clone();
        let mut x87_count = 0usize;
        let mut last_x87_end = start;
        let mut written_gprs = 0u32;
        let mut hoisted_shadows = self.shadows.guarded_load_at(start);
        let mut best_hoisted = hoisted_shadows;
        let mut deferred_dirty = false;
        let mut need_clean_deferred = false;
        let mut best_need_clean_deferred = false;
        let limit = (start + MAX_RUN_INSTRUCTIONS).min(instructions.len());
        for pos in start..limit {
            let insn = &instructions[pos];
            if pos > start {
                let prev_next = instructions[pos - 1].next_pc_for(self.isa);
                if insn.pc != prev_next
                    || self.labels.contains_key(&insn.pc)
                    || self.is_soft_mmu(insn.pc)
                    || fast_forwards
                        .binary_search_by_key(&pos, |&(p, _)| p)
                        .is_ok()
                {
                    break;
                }
                let Some(guarded) = self.hoistable_guarded_shadows(start_pc, pos, written_gprs)
                else {
                    break;
                };
                hoisted_shadows |= guarded;
            }
            if fused_flags.get(pos).copied().flatten().is_some() {
                break;
            }
            if is_cacheable_x87(self.isa, self.x64_address_width, &insn.operation) {
                match &insn.operation {
                    Operation::X87(x87_op) => {
                        if matches!(
                            x87_op,
                            X87Operation::Compare {
                                result: X87CompareResult::Rflags,
                                ..
                            }
                        ) {
                            if deferred_dirty {
                                break;
                            }
                            need_clean_deferred = true;
                        }
                        let mut trial = sim.clone();
                        if !trial.step(x87_op) {
                            break;
                        }
                        sim = trial;
                    }
                    Operation::X64FpStatus { .. } => {}
                    _ => unreachable!("checked cacheable x87"),
                }
                x87_count += 1;
                last_x87_end = pos + 1;
                best_sim = sim.clone();
                best_hoisted = hoisted_shadows;
                best_need_clean_deferred = need_clean_deferred;
            } else if is_cacheable_interleaved(self.isa, self.x64_address_width, &insn.operation) {
                let dead = dead_flags.get(pos).copied().unwrap_or(false);
                if !dead && !Self::x64_keeps_deferred(&insn.operation) {
                    deferred_dirty = true;
                }
            } else {
                break;
            }
            written_gprs |= self.shadows.x86_writes(&insn.operation, &self.aliases);
        }
        (x87_count >= 2).then_some(X87RunPlan {
            start,
            end: last_x87_end,
            need_empty_mask: best_sim.need_empty_mask,
            need_nonempty_mask: best_sim.need_nonempty_mask,
            need_load_mask: best_sim.need_load_mask,
            hoisted_shadows: best_hoisted,
            need_clean_deferred: best_need_clean_deferred,
        })
    }

    /// 尝试以 `d20..d27` 块内寄存器缓存发射一段连续 x87（及穿插纯整数）指令；
    /// 命中时返回 `Some(end)`（已发射 `start..end`），未命中返回 `None`。
    pub(in crate::backend) fn try_emit_x87_cached_run(
        &mut self,
        instructions: &[Instruction],
        start: usize,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        fast_forwards: &[(usize, u64)],
    ) -> Result<Option<usize>, CompileError> {
        let Some(plan) =
            self.plan_x87_run(instructions, start, dead_flags, fused_flags, fast_forwards)
        else {
            return Ok(None);
        };
        let slow_label = self.code.new_dynamic_label();
        let done_label = self.code.new_dynamic_label();
        let end_next_pc = instructions[plan.end - 1].next_pc_for(self.isa);
        self.x87_slow_runs.push(X87SlowRun {
            label: slow_label,
            done: done_label,
            start: plan.start,
            end: plan.end,
            next_pc: end_next_pc,
            hoisted_shadows: plan.hoisted_shadows,
        });
        self.current_pc = instructions[plan.start].pc;
        self.checkpoint(Pc::Guest(instructions[plan.start].pc), 0, false);
        self.shadow_hoist_x87_run(plan.hoisted_shadows, instructions[plan.start].pc);
        self.x87_cache_emit_entry_guard(&plan, slow_label);

        let mut sim = CacheSim::new();
        for (pos, insn) in instructions
            .iter()
            .enumerate()
            .take(plan.end)
            .skip(plan.start)
        {
            self.current_pc = insn.pc;
            self.checkpoint(Pc::Guest(insn.pc), 0, false);
            self.shadow_load_except(pos, plan.hoisted_shadows);
            match insn.operation {
                Operation::X87(x87_op) => self.x87_cache_emit_op(insn, x87_op, &mut sim)?,
                Operation::X64FpStatus {
                    destination: Some(destination),
                    address: None,
                } => self.x87_cache_emit_fp_status(insn, destination, &sim)?,
                _ => {
                    self.x87_emit_interleaved_op(
                        insn,
                        dead_flags.get(pos).copied().unwrap_or(false),
                    )?;
                }
            }
        }
        let final_state = sim.snapshot();
        self.x87_cache_set_recovery(final_state);
        self.checkpoint(Pc::Guest(end_next_pc), 0, false);
        self.x87_cache_emit_flush(final_state);
        self.x87_cache_clear_recovery();
        self.checkpoint(Pc::Guest(end_next_pc), 0, false);
        self.code.dynamic_label(done_label);
        self.known_flags = None;
        self.known_plain_rotate = false;
        self.known_shift = None;
        self.known_preserved_carry = false;
        self.x64_deferred_dirty = true;
        Ok(Some(plan.end))
    }

    /// 在块尾落空之后、`finish_x87_fallbacks` 之前发射所有缓存段冷回退运行体。
    pub(in crate::backend) fn finish_x87_slow_runs(
        &mut self,
        instructions: &[Instruction],
        dead_flags: &[bool],
    ) -> Result<(), CompileError> {
        let base = (self.recovery_base.clone(), self.recovery_base_id);
        let saved_round = self.x64_fast_round;
        self.recovery_base = Layout::default();
        self.recovery_base_id = 0;
        // 冷运行体仅在非 PC=2 / 非 RN / 栈故障 / 64 位尾数时进入，关闭 Tier 2 避免冗余守卫。
        self.x64_fast_round = crate::target::X64FastRound::Precise;
        let result = self.emit_x87_slow_run_bodies(instructions, dead_flags);
        self.x64_fast_round = saved_round;
        (self.recovery_base, self.recovery_base_id) = base;
        result
    }

    fn emit_x87_slow_run_bodies(
        &mut self,
        instructions: &[Instruction],
        dead_flags: &[bool],
    ) -> Result<(), CompileError> {
        for run in std::mem::take(&mut self.x87_slow_runs) {
            self.code.dynamic_label(run.label);
            self.known_flags = None;
            self.known_plain_rotate = false;
            self.known_shift = None;
            self.known_preserved_carry = false;
            self.x64_deferred_dirty = true;
            for (pos, insn) in instructions
                .iter()
                .enumerate()
                .take(run.end)
                .skip(run.start)
            {
                self.current_pc = insn.pc;
                self.checkpoint(Pc::Guest(insn.pc), 0, false);
                self.shadow_load_except(pos, run.hoisted_shadows);
                self.x87_emit_interleaved_op(insn, dead_flags.get(pos).copied().unwrap_or(false))?;
            }
            self.checkpoint(Pc::Guest(run.next_pc), 0, false);
            let done = run.done;
            dynasm!(self.code; .arch aarch64; b =>done);
        }
        Ok(())
    }
}
