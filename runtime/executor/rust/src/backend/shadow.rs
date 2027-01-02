//! A64、x64 与 32 位 x86 产物的基址影子：把循环或块内收益最大的若干 guest 基址加上
//! 窗口基址后放入专用原生寄存器（x64/x86 为 x29/x30 及共享暂存 x25/x26，A64 为区域
//! 剩余空闲 GPR），使 `[基址 + 位移]`、`[基址 + 索引]` 与成对访存不再重复做窗口加法。
//! 32 位 `Isa::X86` 对零位移使用无守卫 `UXTW` 影子，对有位移（`|disp| <= 4064`）在装入
//! 时做 3 指令零 NZCV 32 位回绕守卫，回绕边界跳转至产物尾部无影子慢路径体，保持
//! 100% 精确 32 位语义。发射完成后再按真实机器码做同样的必达分析，任何读取点上影子
//! 可能过期就放弃影子重新发射。
mod analysis;
mod cfg;
pub(super) mod machine;
#[cfg(test)]
mod tests;
mod verify;

use super::{Compiler, aliases::Aliases, control::range::ConditionalBranch};
use crate::{ir::*, recovery::Pc, source::Isa, target::Target};
use cfg::{Cfg, Channel, natural_loops};
use dynasm::dynasm;
use dynasmrt::DynasmApi;
use std::collections::BTreeSet;

pub(super) const MAX_SHADOWS: usize = 4;
const X64_REGISTERS: [u8; 2] = [29, 30];
const X64_SCRATCH_REGISTERS: [u8; 2] = [25, 26];
/// A64 借用空闲 GPR 需在区域入口/出口各做一次 Frame 存/取，而直线段已有 `x16` 基址复用；
/// 阈值取 8（等价于至少 1 次循环体命中 `weight=8`），避免直线段为省一次 `x16` 加法引入存取开销。
const A64_MIN_SCORE: i64 = 8;
/// 32 位 `Isa::X86` 受守卫有位移影子每次装入含 3 指令回绕守卫 + 1 指令装入（4 指令）并附冷慢路径体；
/// 阈值取 4（`LRCPC2` 下至少 3 次有位移访存或 1 次循环命中），保证热路径严格净缩短。
const X86_GUARDED_MIN_SCORE: i64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HelperCallSite {
    adr_word: u32,
    br_word: u32,
    returns: [u32; 2],
    return_count: u8,
    gpr_writes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shadows {
    isa: Isa,
    /// 第 k 项是 `(shadowed_base_hw, shadow_carrier_hw)`。
    slots: [Option<(u8, u8)>; MAX_SHADOWS],
    /// 位 k 表示第 k 槽使用共享暂存载体（x64/x86 的 `x25`/`x26`），校验仅核对记录的影子读点。
    shared_mask: u8,
    /// 位 k 表示第 k 槽是含非零位移使用的 `Isa::X86` 受守卫影子，装入前须检 32 位回绕边界。
    guarded_mask: u8,
    /// 循环头标签前需要一次性提升装入的影子（位 k）。
    hoist: Vec<u8>,
    /// 每条指令开头需要装入的影子（位 k）。
    load: Vec<u8>,
    /// 每条指令的访存可以使用的影子（位 k）：开头已有效或刚装入。
    usable: Vec<u8>,
    /// 发射期记录的共享槽影子读点 `(word_index, slot_bit)`，供 `verify` 逐点核对必达。
    shared_reads: Vec<(u32, u8)>,
    /// 发射期记录的冷路径 Helper 调用点；跳板保存 x29/x30 与未改写 guest GPR。
    helper_calls: Vec<HelperCallSite>,
    /// 正在发射的指令下标。
    position: usize,
}

impl Default for Shadows {
    fn default() -> Self {
        Self {
            isa: Isa::X64,
            slots: [None; MAX_SHADOWS],
            shared_mask: 0,
            guarded_mask: 0,
            hoist: Vec::new(),
            load: Vec::new(),
            usable: Vec::new(),
            shared_reads: Vec::new(),
            helper_calls: Vec::new(),
            position: 0,
        }
    }
}

impl Shadows {
    pub(super) fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    pub(super) fn has_shared(&self) -> bool {
        self.shared_mask != 0
    }

    pub(super) fn has_guarded(&self) -> bool {
        self.guarded_mask != 0
    }

    pub(super) fn shared_mask(&self) -> u8 {
        self.shared_mask
    }

    pub(super) fn guarded_load_at(&self, position: usize) -> u8 {
        self.load.get(position).copied().unwrap_or(0) & self.guarded_mask
    }

    pub(super) fn slot_base(&self, slot: usize) -> Option<u8> {
        self.slots.get(slot).and_then(|s| s.map(|(base, _)| base))
    }

    /// 供 `x87` 缓存段规划计算指令写入的 guest GPR 位图，确保仅提升未被段内前置指令改写的基址。
    pub(super) fn x86_writes(&self, operation: &Operation, aliases: &Aliases) -> u32 {
        analysis::writes(self.isa, operation, aliases)
    }

    /// 所有可能从热路径因 32 位回绕守卫跳向无影子慢路径体的 guest PC。
    pub(super) fn guarded_pcs(&self, instructions: &[Instruction]) -> Vec<u64> {
        if self.guarded_mask == 0 {
            return Vec::new();
        }
        let mut pcs = Vec::new();
        for (pos, insn) in instructions.iter().enumerate() {
            let load = self.load.get(pos).copied().unwrap_or(0);
            let hoist = self.hoist.get(pos).copied().unwrap_or(0);
            let x87_start = matches!(insn.operation, Operation::X87(_))
                && (pos == 0 || !matches!(instructions[pos - 1].operation, Operation::X87(_)));
            if ((load | hoist) & self.guarded_mask) != 0 || x87_start {
                pcs.push(insn.pc);
            }
        }
        pcs
    }

    fn pairs(&self) -> impl Iterator<Item = (usize, u8, u8)> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(k, slot)| slot.map(|(base, register)| (k, base, register)))
    }

    /// 本影子计划实际占用的载体寄存器（供 A64 登记进 `Aliases::saved_gprs`）。
    pub(super) fn carriers(&self) -> impl Iterator<Item = u8> + '_ {
        self.pairs().map(|(_, _, register)| register)
    }

    /// 装入影子的唯一编码：`Isa::X86` 为 `ADD Xshadow, X27, Wbase, UXTW`，其余为 `ADD Xshadow, X27, Xbase`。
    fn load_word(isa: Isa, base: u8, register: u8) -> u32 {
        let opcode = if isa == Isa::X86 {
            0x8b20_4360
        } else {
            0x8b00_0360
        };
        opcode | (u32::from(base) << 16) | u32::from(register)
    }

    fn rank_scores(
        scores: &[i64; 32],
        max_base: u8,
        min_score_of: &impl Fn(u8) -> i64,
        exclude_mask: u32,
    ) -> Vec<u8> {
        let mut order: Vec<u8> = (0..max_base)
            .filter(|&b| exclude_mask & (1 << b) == 0 && scores[usize::from(b)] >= min_score_of(b))
            .collect();
        order.sort_by_key(|&base| std::cmp::Reverse(scores[usize::from(base)]));
        order
    }

    fn pick_scratch_pair(
        scores_25: &[i64; 32],
        scores_26: &[i64; 32],
        max_base: u8,
        min_score_of: &impl Fn(u8) -> i64,
        exclude_mask: u32,
    ) -> [Option<u8>; 2] {
        let top_25 = Self::rank_scores(scores_25, max_base, min_score_of, exclude_mask);
        let top_26 = Self::rank_scores(scores_26, max_base, min_score_of, exclude_mask);
        let mut best = (0i64, [None, None]);
        for b25 in top_25.iter().take(2).copied().map(Some).chain([None]) {
            let s25 = b25.map_or(0, |b| scores_25[usize::from(b)]);
            for b26 in top_26.iter().take(2).copied().map(Some).chain([None]) {
                if b25.is_some() && b25 == b26 {
                    continue;
                }
                let total = s25 + b26.map_or(0, |b| scores_26[usize::from(b)]);
                if total > best.0 {
                    best = (total, [b25, b26]);
                }
            }
        }
        best.1
    }

    fn build_plan(
        isa: Isa,
        len: usize,
        slots: [Option<(u8, u8)>; MAX_SHADOWS],
        shared_mask: u8,
        ch_preserved: &Channel,
        scratch_channels: &[Option<Channel>; 2],
        displaced_uses: &[u32],
        no_load: Option<&[bool]>,
    ) -> Self {
        let (mut hoist, mut load, mut usable) = (vec![0u8; len], vec![0u8; len], vec![0u8; len]);
        let mut guarded_mask = 0u8;
        for pos in 0..len {
            let forbid_load = no_load.is_some_and(|flags| flags[pos]);
            for (k, slot) in slots.iter().enumerate() {
                let Some((base, _)) = slot else { continue };
                let bit = 1u32 << base;
                let ch = match k {
                    2 => scratch_channels[0].as_ref().expect("x25 channel"),
                    3 => scratch_channels[1].as_ref().expect("x26 channel"),
                    _ => ch_preserved,
                };
                if ch.hoist[pos] & bit != 0 {
                    hoist[pos] |= 1 << k;
                }
                if ch.uses[pos] & bit != 0 {
                    if ch.fresh[pos] & bit != 0 {
                        usable[pos] |= 1 << k;
                    } else if !forbid_load {
                        usable[pos] |= 1 << k;
                        load[pos] |= 1 << k;
                    }
                    if isa == Isa::X86
                        && usable[pos] & (1 << k) != 0
                        && displaced_uses[pos] & bit != 0
                    {
                        guarded_mask |= 1 << k;
                    }
                }
            }
        }
        Self {
            isa,
            slots,
            shared_mask,
            guarded_mask,
            hoist,
            load,
            usable,
            shared_reads: Vec::new(),
            helper_calls: Vec::new(),
            position: 0,
        }
    }

    fn plan_scratch(
        cfg: &Cfg<'_>,
        uses: &[u32],
        clobber_masks: &[u8],
        min_score_of: &impl Fn(u8) -> i64,
        assigned_bases: u32,
        slots: &mut [Option<(u8, u8)>; MAX_SHADOWS],
    ) -> (u8, [Option<Channel>; 2]) {
        let ch_25 = cfg.scratch_channel(uses, clobber_masks, analysis::CLOBBER_X25);
        let ch_26 = cfg.scratch_channel(uses, clobber_masks, analysis::CLOBBER_X26);
        let pair = Self::pick_scratch_pair(
            &ch_25.scores,
            &ch_26.scores,
            cfg.max_base,
            min_score_of,
            assigned_bases,
        );
        let mut shared_mask = 0u8;
        for (offset, (base, &carrier)) in pair.into_iter().zip(&X64_SCRATCH_REGISTERS).enumerate() {
            if let Some(base) = base {
                slots[2 + offset] = Some((base, carrier));
                shared_mask |= 1 << (2 + offset);
            }
        }
        (shared_mask, [Some(ch_25), Some(ch_26)])
    }

    fn fused_interior(len: usize, fused_flags: &[Option<usize>]) -> Vec<bool> {
        let mut interior = vec![false; len];
        for (pos, consumer) in fused_flags.iter().enumerate() {
            if let Some(end) = *consumer {
                for flag in interior.iter_mut().take(end + 1).skip(pos + 1) {
                    *flag = true;
                }
            }
        }
        interior
    }

    /// `entries` 是前驱之外还能从产物外进入的 guest PC（区域入口、调用续点、
    /// 原子续点）；影子在那里视为未装入（序言循环头除外）。
    pub(super) fn plan(
        isa: Isa,
        instructions: &[Instruction],
        entries: &[u64],
        targets: &BTreeSet<u64>,
        continuations: &[u64],
        aliases: &Aliases,
        dead_flags: &[bool],
        fused_flags: &[Option<usize>],
        target: Target,
        allow_scratch: bool,
        allow_x86_displaced: bool,
    ) -> Self {
        let (carriers, base_min_score, max_base) = match isa {
            Isa::X64 => (&X64_REGISTERS[..], 1i64, 16u8),
            Isa::X86 if analysis::x86_disqualifies_shadows(instructions) => {
                return Self::default();
            }
            Isa::X86 => (&X64_REGISTERS[..], 1i64, 8u8),
            Isa::A64 if aliases.is_exclusive() || aliases.free_gprs().is_empty() => {
                return Self::default();
            }
            Isa::A64 => (
                &aliases.free_gprs()[..aliases.free_gprs().len().min(2)],
                A64_MIN_SCORE,
                31u8,
            ),
        };
        let x86_ordered = isa == Isa::X86
            && (target.x64_tso().orders_scalar_loads() || target.x64_tso().orders_scalar_stores())
            && (target.native().lrcpc2() || target.native().lrcpc());
        let allow_disp = isa == Isa::X86 && allow_x86_displaced;
        let (uses, displaced_uses): (Vec<u32>, Vec<u32>) = instructions
            .iter()
            .map(|i| analysis::uses(isa, &i.operation, aliases, allow_disp, x86_ordered))
            .unzip();
        if uses.iter().all(|&set| set == 0) {
            return Self::default();
        }
        let all_displaced = displaced_uses.iter().fold(0u32, |acc, &m| acc | m);
        let index: analysis::Index = instructions
            .iter()
            .enumerate()
            .map(|(p, i)| (i.pc, p))
            .collect();
        let writes: Vec<u32> = instructions
            .iter()
            .map(|i| analysis::writes(isa, &i.operation, aliases))
            .collect();
        let successors: Vec<[Option<usize>; 2]> = instructions
            .iter()
            .map(|i| analysis::successors(isa, i, &index, continuations))
            .collect();
        let weights = analysis::weights(&successors);
        let loops = natural_loops(instructions, entries, targets, &index, &successors);
        let fused_interior = (allow_disp && all_displaced != 0)
            .then(|| Self::fused_interior(instructions.len(), fused_flags));
        let bonus_uses = (allow_disp && x86_ordered).then_some(displaced_uses.as_slice());
        let cfg = Cfg {
            len: instructions.len(),
            entries,
            index: &index,
            writes: &writes,
            successors: &successors,
            loops: &loops,
            weights: &weights,
            max_base,
            no_load: fused_interior.as_deref(),
            bonus_uses,
        };
        let min_score_of = |base: u8| {
            if isa == Isa::X86 && all_displaced & (1 << base) != 0 {
                X86_GUARDED_MIN_SCORE
            } else {
                base_min_score
            }
        };
        let ch_preserved = cfg.analyze_channel(uses.clone(), None);
        let primary = Self::rank_scores(&ch_preserved.scores, max_base, &min_score_of, 0);
        let mut slots = [None; MAX_SHADOWS];
        let mut assigned_bases = 0u32;
        for (k, (base, &carrier)) in primary.into_iter().zip(carriers).enumerate() {
            slots[k] = Some((base, carrier));
            assigned_bases |= 1 << base;
        }
        let (shared_mask, scratch_channels) =
            if isa.is_x86_family() && allow_scratch && slots[0].is_some() && slots[1].is_some() {
                let clobbers: Vec<u8> = instructions
                    .iter()
                    .enumerate()
                    .map(|(p, i)| {
                        analysis::x64_scratch_clobbers(
                            &i.operation,
                            dead_flags.get(p).copied().unwrap_or(false),
                            fused_flags.get(p).copied().flatten().is_some(),
                            target.x64_fast_nan(),
                            target.x64_fast_round(),
                            target.native().crc(),
                        )
                    })
                    .collect();
                Self::plan_scratch(
                    &cfg,
                    &uses,
                    &clobbers,
                    &min_score_of,
                    assigned_bases,
                    &mut slots,
                )
            } else {
                (0, [None, None])
            };
        if slots.iter().all(Option::is_none) {
            return Self::default();
        }
        Self::build_plan(
            isa,
            instructions.len(),
            slots,
            shared_mask,
            &ch_preserved,
            &scratch_channels,
            &displaced_uses,
            fused_interior.as_deref(),
        )
    }

    pub(super) fn record_helper_call(
        &mut self,
        adr_word: u32,
        br_word: u32,
        returns: [u32; 2],
        return_count: u8,
        gpr_writes: u32,
    ) {
        self.helper_calls.push(HelperCallSite {
            adr_word,
            br_word,
            returns,
            return_count,
            gpr_writes,
        });
    }
}

impl Compiler {
    /// 访存地址的影子原生寄存器；只在规划允许本指令使用该影子时给出。
    /// 若返回共享暂存槽（`x25`/`x26`），同步登记当前字偏移供 `Shadows::verify` 核对必达。
    pub(super) fn shadow_of(&mut self, address: &Address) -> Option<u8> {
        let (base, displaced) = analysis::candidate(self.isa, address, &self.aliases)?;
        let pos = self.shadows.position;
        let usable = self.shadows.usable.get(pos).copied().unwrap_or(0);
        let guarded = self.shadows.guarded_mask;
        let (slot, register) = self.shadows.pairs().find_map(|(k, shadowed, register)| {
            let bit = 1u8 << k;
            (shadowed == base && usable & bit != 0 && (!displaced || guarded & bit != 0))
                .then_some((k, register))
        })?;
        let bit = 1u8 << slot;
        if self.shadows.shared_mask & bit != 0 {
            self.shadows
                .shared_reads
                .push(((self.code.offset().0 / 4) as u32, bit));
        }
        Some(register)
    }

    fn emit_shadow_loads(&mut self, mask: u8, slow_pc: u64) {
        if mask == 0 {
            return;
        }
        let guarded = self.shadows.guarded_mask;
        let isa = self.isa;
        let slots = self.shadows.slots;
        for (k, slot) in slots.iter().enumerate() {
            let Some((base, register)) = *slot else {
                continue;
            };
            if mask & (1 << k) == 0 {
                continue;
            }
            if guarded & (1 << k) != 0 {
                let slow = self.x86_slow_labels[&slow_pc];
                // w16 = (Wbase + 4096) mod 2^32；右移 13 为 0 当且仅当
                // Wbase < 4096 或 Wbase >= 0xffff_f000（±4064 位移可能 32 位回绕）。
                dynasm!(self.code; .arch aarch64
                    ; add w16, WSP(base), 1, lsl 12
                    ; lsr w16, w16, 13
                );
                self.conditional_branch(
                    ConditionalBranch::Zero {
                        register: 16,
                        wide: false,
                        nonzero: false,
                    },
                    slow,
                );
            }
            self.code.push_u32(Shadows::load_word(isa, base, register));
        }
    }

    /// 循环头标签前：在前驱完成、循环头对齐填充与标签绑定之前，一次性装入循环不变量
    /// 影子。位于循环头 `pc` 的恢复点内，异步中断时从循环头重入。
    pub(super) fn shadow_hoist(&mut self, position: usize, pc: u64) {
        let hoist = self.shadows.hoist.get(position).copied().unwrap_or(0);
        if hoist == 0 {
            return;
        }
        self.checkpoint(Pc::Guest(pc), 0, false);
        self.emit_shadow_loads(hoist, pc);
    }

    /// 指令开头：装入本指令要用、此刻可能过期的影子。位于指令开头的恢复点内，
    /// 被打断时整条指令重做。
    pub(super) fn shadow_load(&mut self, position: usize) {
        self.shadow_load_except(position, 0);
    }

    /// 与 `shadow_load` 相同，但跳过已在 `x87` 缓存段入口提前装入的槽位 `skip_mask`。
    pub(super) fn shadow_load_except(&mut self, position: usize, skip_mask: u8) {
        self.shadows.position = position;
        let load = self.shadows.load.get(position).copied().unwrap_or(0) & !skip_mask;
        self.emit_shadow_loads(load, self.current_pc);
    }

    /// `x87` 缓存段入口守卫之前一次性装入段内所需的非共享受守卫影子，避免缓存激活后
    /// 回绕守卫跳入慢路径丢失脏 `d20..d27` 槽。
    pub(super) fn shadow_hoist_x87_run(&mut self, mask: u8, start_pc: u64) {
        self.emit_shadow_loads(mask, start_pc);
    }
}
