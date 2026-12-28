//! Soft-MMU 块首快路径总规划与 `PTE == 0` 快慢双路径分流（Fast/Slow Split）。

use super::super::address::{add_extended_reg, add_sub_imm};
use super::{CompileError, Compiler, sp_cache::is_a64_sp_memory_op, split_analysis::PrefixOrigin};
use crate::{
    backend::{aliases::Aliases, control::range::ConditionalBranch},
    ir::*,
    recovery::Pc,
    soft_mmu::SoftMmuMode,
    source::Isa,
    state::Frame,
};
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi};
use std::collections::BTreeSet;

/// 块首双路径复制的指令数上限，避免超大冷块撑大 L1 Arena。
const MAX_DUAL_BODY_INSTRUCTIONS: usize = 256;
/// 块首 `PTE == 0` 守卫最多检查的独立基址数（如 `memcpy` 为 2、`memset`/`strlen` 为 1）。
const MAX_SPLIT_GUARDS: usize = 4;

/// 块首 `PTE == 0` 守卫的单个基址检查项（支持可选索引与 `[min_off, max_end)` 跨页覆盖区间）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) struct BaseGuard {
    pub register: Register,
    pub index: Option<AddressIndex>,
    pub addr_width: AddressWidth,
    pub min_off: i32,
    pub max_end: i32,
}

/// Soft-MMU 块的块首双路径执行计划。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::backend) enum SoftMmuFastPath {
    #[default]
    None,
    /// 块首检查每个基址满足 `PTE == 0` 且非跨 4 KiB：命中走 100% 无损原生 Fast Body，
    /// 否则跳 Soft-MMU Slow Body（Uniform→Mixed 过渡至多触发 1 次单步故障，零活锁）。
    FastSlowSplit { guards: Vec<BaseGuard> },
    /// A64 块级 `SP` 基址缓存：块首检查 `SP + sp_delta + [min_off, max_end)` 落于同一 4 KiB 页
    /// 且 16 字节对齐，查 1 次平坦 PTE 将 `sp + sp_delta + alias_delta` 装入空闲载体 `carrier`；
    /// 命中（含 Uniform 与 M2 混合栈）走单条 `[carrier, #off]` 快体，未命中走完整 Soft-MMU 慢体。
    A64SpCache {
        carrier: u8,
        sp_delta: i32,
        min_off: i32,
        max_end: i32,
        needs_read: bool,
        needs_write: bool,
        cached_pcs: BTreeSet<u64>,
    },
}

impl Compiler {
    /// 为 `SoftMmuMode::Deopt` 块规划块首快路径（A64 块级 SP 缓存或块首 Fast/Slow 分流）。
    pub(in crate::backend) fn plan_soft_mmu_fast_path(
        isa: Isa,
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
        continuations: &[u64],
        mode: SoftMmuMode<'_>,
        has_a64_exclusive: bool,
        needs_atomic_sync: bool,
        has_execution_entry: bool,
        aliases: &mut Aliases,
    ) -> SoftMmuFastPath {
        let SoftMmuMode::Deopt(plan) = mode else {
            return SoftMmuFastPath::None;
        };
        if has_a64_exclusive
            || needs_atomic_sync
            || !continuations.is_empty()
            || has_execution_entry
            || instructions.is_empty()
            || instructions.len() > MAX_DUAL_BODY_INSTRUCTIONS
            || (!plan.allow_fast_slow_split && !plan.allow_sp_cache)
        {
            return SoftMmuFastPath::None;
        }
        // 含任意原子指令或 A64 独占指令时不双路径复制，避免 `atomic_resumes` 重复键。
        if instructions.iter().any(|inst| {
            matches!(
                inst.operation,
                Operation::CompareSwap { .. }
                    | Operation::AtomicRmw { .. }
                    | Operation::ExclusiveLoad { .. }
                    | Operation::ExclusiveLoadPair { .. }
                    | Operation::ExclusiveStore { .. }
                    | Operation::ExclusiveStorePair { .. }
            ) || (isa.is_x86_family() && Self::needs_atomic_exclusion(&inst.operation))
        }) {
            return SoftMmuFastPath::None;
        }

        let deopted: Vec<&Instruction> = instructions
            .iter()
            .filter(|inst| plan.deopt_pcs.contains(&inst.pc))
            .collect();
        if deopted.is_empty() {
            return SoftMmuFastPath::None;
        }

        let has_loop = instructions.iter().any(|inst| {
            matches!(
                inst.operation,
                Operation::Exit {
                    kind: ExitKind::Jump,
                    target: Value::Immediate(target),
                    ..
                }
                | Operation::X86(X86Operation::Loop { target, .. })
                    if target <= inst.pc
            ) || matches!(
                inst.operation,
                Operation::X64String { repeat: true, .. }
                    | Operation::X64CompareString {
                        repeat: Some(_),
                        ..
                    }
            )
        });

        let all_deopted_are_a64_sp = isa == Isa::A64
            && deopted
                .iter()
                .all(|inst| is_a64_sp_memory_op(&inst.operation));

        // 若块内去优化点全部为 A64 `[sp, #off]`（典型 M2 混合栈批量去优化场景），优先走
        // `A64SpCache`（对 Uniform 与 M2 混合栈均命中单指令快体，而 Fast/Slow 仅命中 Uniform）。
        if all_deopted_are_a64_sp
            && plan.allow_sp_cache
            && let Some(sp_cache) = Self::plan_a64_sp_cache(
                instructions,
                entry_pc,
                targets,
                &plan.deopt_pcs,
                has_loop,
                aliases,
            )
        {
            return sp_cache;
        }

        if plan.allow_fast_slow_split
            && (has_loop || deopted.len() >= 2)
            && let Some(split) =
                Self::plan_fast_slow_split(isa, instructions, entry_pc, targets, &deopted)
        {
            return split;
        }

        if isa == Isa::A64
            && plan.allow_sp_cache
            && let Some(sp_cache) = Self::plan_a64_sp_cache(
                instructions,
                entry_pc,
                targets,
                &plan.deopt_pcs,
                has_loop,
                aliases,
            )
        {
            return sp_cache;
        }

        SoftMmuFastPath::None
    }

    fn plan_fast_slow_split(
        isa: Isa,
        instructions: &[Instruction],
        entry_pc: u64,
        targets: &BTreeSet<u64>,
        deopted: &[&Instruction],
    ) -> Option<SoftMmuFastPath> {
        let prefix = Self::analyze_linear_prefix(instructions, entry_pc, targets);
        let mut guards: Vec<BaseGuard> = Vec::new();
        for inst in deopted {
            let spans = Self::extract_access_spans(isa, &inst.operation)?;
            for span in spans {
                let (register, total_off) = match prefix.at(inst.pc, span.base) {
                    Some(PrefixOrigin::Unknown) => return None,
                    Some(PrefixOrigin::LiveIn { reg, delta }) => {
                        (reg, span.off.checked_add(delta)?)
                    }
                    None => (span.base, span.off),
                };
                if !Self::guardable_register(isa, register) {
                    return None;
                }
                let index = match span.index {
                    None => None,
                    Some(idx) => match prefix.at(inst.pc, idx.register) {
                        Some(PrefixOrigin::Unknown) => return None,
                        Some(PrefixOrigin::LiveIn { reg, delta: 0 })
                            if Self::guardable_register(isa, reg) =>
                        {
                            Some(AddressIndex {
                                register: reg,
                                ..idx
                            })
                        }
                        Some(PrefixOrigin::LiveIn { .. }) => return None,
                        None if Self::guardable_register(isa, idx.register) => Some(idx),
                        None => return None,
                    },
                };
                if let Some(idx) = index
                    && idx.shift > 4
                {
                    return None;
                }
                let min_off = i32::try_from(total_off).ok()?;
                let max_end = min_off.checked_add(span.bytes)?;
                if let Some(existing) = guards
                    .iter_mut()
                    .find(|g| g.register == register && g.index == index)
                {
                    if existing.addr_width != span.addr_width {
                        return None;
                    }
                    existing.min_off = existing.min_off.min(min_off);
                    existing.max_end = existing.max_end.max(max_end);
                } else {
                    if guards.len() >= MAX_SPLIT_GUARDS {
                        return None;
                    }
                    guards.push(BaseGuard {
                        register,
                        index,
                        addr_width: span.addr_width,
                        min_off,
                        max_end,
                    });
                }
            }
        }
        if guards.is_empty() {
            return None;
        }
        for g in &guards {
            let span = g.max_end.checked_sub(g.min_off)?;
            if span <= 0 || span > 4096 || !(-4095..=4095).contains(&g.min_off) {
                return None;
            }
        }
        Some(SoftMmuFastPath::FastSlowSplit { guards })
    }

    /// 发射块首 Soft-MMU 守卫（零额外 GPR、零 NZCV 改写）：未命中跳 `slow_entry`，命中落入快路径体。
    pub(in crate::backend) fn emit_soft_mmu_entry_guard(
        &mut self,
        entry_pc: u64,
        fast_path: &SoftMmuFastPath,
        slow_entry: DynamicLabel,
    ) -> Result<(), CompileError> {
        self.checkpoint(Pc::Guest(entry_pc), 0, false);
        match fast_path {
            SoftMmuFastPath::None => Ok(()),
            SoftMmuFastPath::FastSlowSplit { guards } => {
                self.emit_fast_slow_guard(guards, slow_entry)
            }
            SoftMmuFastPath::A64SpCache {
                carrier,
                sp_delta,
                min_off,
                max_end,
                needs_read,
                needs_write,
                ..
            } => self.emit_a64_sp_cache_guard(
                *carrier,
                *sp_delta,
                *min_off,
                *max_end,
                *needs_read,
                *needs_write,
                slow_entry,
            ),
        }
    }

    fn emit_fast_slow_guard(
        &mut self,
        guards: &[BaseGuard],
        slow_entry: DynamicLabel,
    ) -> Result<(), CompileError> {
        for guard in guards {
            if guard.register == Register::Sp {
                dynasm!(self.code; .arch aarch64; sub x16, sp, x27);
            } else {
                let hw = self.read(Value::Register(guard.register), 16)?;
                if hw != 16 {
                    dynasm!(self.code; .arch aarch64; mov x16, X(hw));
                }
            }
            if let Some(idx) = guard.index {
                let idx_hw = self.read(Value::Register(idx.register), 17)?;
                self.code.push_u32(add_extended_reg(
                    16,
                    16,
                    u32::from(idx_hw),
                    idx.extend,
                    u32::from(idx.shift),
                ));
            }
            if guard.min_off != 0 {
                self.code.push_u32(add_sub_imm(
                    guard.min_off < 0,
                    16,
                    16,
                    guard.min_off.unsigned_abs(),
                    false,
                ));
            }
            if guard.addr_width == AddressWidth::Bits32 {
                dynasm!(self.code; .arch aarch64; mov w16, w16);
            }
            let span = (guard.max_end - guard.min_off) as u32;
            if span > 1 {
                dynasm!(self.code; .arch aarch64;
                    add x17, x16, span - 1;
                    eor x17, x17, x16
                );
                self.conditional_branch(
                    ConditionalBranch::Bit {
                        register: 17,
                        bit: 12,
                        nonzero: true,
                    },
                    slow_entry,
                );
            }
            self.load64(17, Frame::WINDOW_SIZE);
            dynasm!(self.code; .arch aarch64;
                sub x17, x16, x17;
                bic x17, x17, x16
            );
            self.conditional_branch(
                ConditionalBranch::Bit {
                    register: 17,
                    bit: 63,
                    nonzero: false,
                },
                slow_entry,
            );
            self.load64(17, Frame::PAGE_TABLE);
            dynasm!(self.code; .arch aarch64;
                ror x16, x16, 12;
                ldr x17, [x17, w16, uxtw #3]
            );
            self.conditional_branch(
                ConditionalBranch::Zero {
                    register: 17,
                    wide: true,
                    nonzero: true,
                },
                slow_entry,
            );
        }
        Ok(())
    }
}
