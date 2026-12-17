//! A64 与 x64 产物的基址影子：把循环内收益最大的若干 guest 基址加上窗口基址后
//! 放入专用原生寄存器（x64 为 x29/x30 等，A64 为区域剩余空闲 GPR），使
//! `[基址 + 位移]`、`[基址 + 索引]` 与成对访存不再重复做窗口加法。影子按需装入：
//! IR 上的前向必达分析找出每条访存指令开头影子是否仍与基址一致，不一致才在该指令
//! 开头装入。发射完成后再按真实机器码做同样的必达分析，任何读取点上影子可能过期就
//! 放弃影子重新发射。
mod analysis;
mod machine;
#[cfg(test)]
mod tests;

use super::{Compiler, aliases::Aliases};
use crate::{ir::*, recovery::Pc, source::Isa, target::Target};
use dynasmrt::DynasmApi;
use std::collections::BTreeSet;

pub(super) const MAX_SHADOWS: usize = 4;
const X64_REGISTERS: [u8; 2] = [29, 30];
const X64_SCRATCH_REGISTERS: [u8; 2] = [25, 26];
/// A64 借用空闲 GPR 需在区域入口/出口各做一次 Frame 存/取，而直线段已有 `x16` 基址复用；
/// 阈值取 8（等价于至少 1 次循环体命中 `weight=8`），避免直线段为省一次 `x16` 加法引入存取开销。
const A64_MIN_SCORE: i64 = 8;

/// 区域内唯一外部入口（序言或前驱落空）进入的自然循环：循环头 `header` 在标签之前
/// 提升循环不变量影子，回边落入标签之后，从而每轮循环零次装入。
struct NaturalLoop {
    header: usize,
    body: Vec<usize>,
}

struct Channel {
    uses: Vec<u32>,
    fresh: Vec<u32>,
    hoist: Vec<u32>,
    scores: [i64; 32],
}

fn bfs_reachable(
    len: usize,
    seeds: &[usize],
    successors: &[[Option<usize>; 2]],
    blocked: Option<usize>,
) -> Vec<bool> {
    let mut visited = vec![false; len];
    let mut stack: Vec<usize> = seeds
        .iter()
        .copied()
        .filter(|&s| blocked != Some(s))
        .collect();
    for &seed in &stack {
        visited[seed] = true;
    }
    while let Some(node) = stack.pop() {
        for &next in successors[node].iter().flatten() {
            if blocked != Some(next) && !visited[next] {
                visited[next] = true;
                stack.push(next);
            }
        }
    }
    visited
}

fn loop_body(header: usize, back_preds: &[usize], preds: &[Vec<usize>]) -> Vec<usize> {
    let mut in_loop = vec![false; preds.len()];
    in_loop[header] = true;
    let mut stack: Vec<usize> = back_preds
        .iter()
        .copied()
        .filter(|&p| p != header)
        .collect();
    let mut body = vec![header];
    for &p in &stack {
        in_loop[p] = true;
        body.push(p);
    }
    while let Some(node) = stack.pop() {
        for &pred in &preds[node] {
            if !in_loop[pred] {
                in_loop[pred] = true;
                body.push(pred);
                stack.push(pred);
            }
        }
    }
    body
}

/// 找出所有可安全在循环头标签前提升影子的自然循环（`0 < h < len`）：循环头在
/// `targets` 中且不在 `entries` 中，除紧邻落空前驱 `h - 1` 外的全部可达前驱均被 `h`
/// 支配（真实回边），且 `h - 1` 不显式跳转至 `h`。
fn natural_loops(
    instructions: &[Instruction],
    entries: &[u64],
    targets: &BTreeSet<u64>,
    index: &analysis::Index,
    successors: &[[Option<usize>; 2]],
) -> Vec<NaturalLoop> {
    let len = instructions.len();
    let entry_nodes: Vec<usize> = entries
        .iter()
        .filter_map(|pc| index.get(pc).copied())
        .collect();
    let mut is_entry = vec![false; len];
    for &node in &entry_nodes {
        is_entry[node] = true;
    }
    let reachable = bfs_reachable(len, &entry_nodes, successors, None);
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); len];
    for (u, edges) in successors.iter().enumerate().filter(|&(u, _)| reachable[u]) {
        for &v in edges.iter().flatten() {
            if !preds[v].contains(&u) {
                preds[v].push(u);
            }
        }
    }
    let mut loops = Vec::new();
    for header in 1..len {
        let (pc, pre) = (instructions[header].pc, header - 1);
        if !reachable[header]
            || is_entry[header]
            || !targets.contains(&pc)
            || instructions[pre].next_pc() != pc
            || successors[pre][1] != Some(header)
            || successors[pre][0] == Some(header)
        {
            continue;
        }
        let back: Vec<usize> = preds[header]
            .iter()
            .copied()
            .filter(|&p| p != pre)
            .collect();
        if back.is_empty() {
            continue;
        }
        let outside = bfs_reachable(len, &entry_nodes, successors, Some(header));
        if outside[pre] && back.iter().all(|&p| !outside[p]) {
            loops.push(NaturalLoop {
                header,
                body: loop_body(header, &back, &preds),
            });
        }
    }
    loops
}

struct Cfg<'a> {
    len: usize,
    entries: &'a [u64],
    index: &'a analysis::Index,
    writes: &'a [u32],
    successors: &'a [[Option<usize>; 2]],
    loops: &'a [NaturalLoop],
    weights: &'a [i64],
    max_base: u8,
}

impl Cfg<'_> {
    fn reach_forward(
        &self,
        uses: &[u32],
        clobbers: Option<&[bool]>,
        hoists: &[u32],
    ) -> (Vec<u32>, Vec<u32>) {
        let transfer = |pos: usize, f: u32| {
            if clobbers.is_some_and(|flags| flags[pos]) {
                0
            } else {
                (f | uses[pos]) & !self.writes[pos]
            }
        };
        let mut fresh: Vec<Option<u32>> = vec![None; self.len];
        let mut pending = Vec::new();
        for pc in self.entries {
            if let Some(&position) = self.index.get(pc)
                && fresh[position] != Some(0)
            {
                fresh[position] = Some(0);
                pending.push(position);
            }
        }
        while let Some(position) = pending.pop() {
            let out = transfer(position, fresh[position].expect("reached instruction"));
            for &next in self.successors[position].iter().flatten() {
                let incoming = if next == position + 1 {
                    out | hoists[next]
                } else {
                    out
                };
                let merged = fresh[next].map_or(incoming, |old| old & incoming);
                if fresh[next] != Some(merged) {
                    fresh[next] = Some(merged);
                    pending.push(next);
                }
            }
        }
        let fresh: Vec<u32> = fresh.into_iter().map(Option::unwrap_or_default).collect();
        let out = (0..self.len).map(|pos| transfer(pos, fresh[pos])).collect();
        (fresh, out)
    }

    fn analyze_channel(&self, uses: Vec<u32>, clobbers: Option<&[bool]>) -> Channel {
        let mut hoist_cand = vec![0u32; self.len];
        for lp in self.loops {
            if clobbers.is_some_and(|flags| lp.body.iter().any(|&pos| flags[pos])) {
                continue;
            }
            let (mut loop_uses, mut loop_writes) = (0u32, 0u32);
            for &pos in &lp.body {
                loop_uses |= uses[pos];
                loop_writes |= self.writes[pos];
            }
            hoist_cand[lp.header] = loop_uses & !loop_writes;
        }
        let (fresh, out) = self.reach_forward(&uses, clobbers, &hoist_cand);
        let mut hoist = vec![0u32; self.len];
        for lp in self.loops {
            hoist[lp.header] = hoist_cand[lp.header] & !out[lp.header - 1];
        }
        let mut scores = [0i64; 32];
        let limit = usize::from(self.max_base);
        for (pos, weight) in self.weights.iter().enumerate() {
            let saved = uses[pos] & fresh[pos];
            for (base, value) in scores[..limit].iter_mut().enumerate() {
                if saved & (1 << base) != 0 {
                    *value += weight;
                }
            }
        }
        Channel {
            uses,
            fresh,
            hoist,
            scores,
        }
    }

    fn scratch_channel(&self, uses: &[u32], clobber_masks: &[u8], bit: u8) -> Channel {
        let clobbers: Vec<bool> = clobber_masks.iter().map(|&m| m & bit != 0).collect();
        let masked = uses
            .iter()
            .zip(&clobbers)
            .map(|(&set, &c)| if c { 0 } else { set })
            .collect();
        self.analyze_channel(masked, Some(&clobbers))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Shadows {
    /// 第 k 项是 `(shadowed_base_hw, shadow_carrier_hw)`。
    slots: [Option<(u8, u8)>; MAX_SHADOWS],
    /// 位 k 表示第 k 槽使用共享暂存载体（x64 的 `x25`/`x26`），校验仅核对记录的影子读点。
    shared_mask: u8,
    /// 循环头标签前需要一次性提升装入的影子（位 k）。
    hoist: Vec<u8>,
    /// 每条指令开头需要装入的影子（位 k）。
    load: Vec<u8>,
    /// 每条指令的访存可以使用的影子（位 k）：开头已有效或刚装入。
    usable: Vec<u8>,
    /// 发射期记录的共享槽影子读点 `(word_index, slot_bit)`，供 `verify` 逐点核对必达。
    shared_reads: Vec<(u32, u8)>,
    /// 正在发射的指令下标。
    position: usize,
}

impl Shadows {
    pub(super) fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    pub(super) fn has_shared(&self) -> bool {
        self.shared_mask != 0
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

    /// `ADD Xshadow, X27, Xbase`：装入影子的唯一编码。
    fn load_word(base: u8, register: u8) -> u32 {
        0x8b00_0000 | (u32::from(base) << 16) | (27 << 5) | u32::from(register)
    }

    fn rank_scores(scores: &[i64; 32], max_base: u8, min_score: i64, exclude_mask: u32) -> Vec<u8> {
        let mut order: Vec<u8> = (0..max_base)
            .filter(|&b| exclude_mask & (1 << b) == 0 && scores[usize::from(b)] >= min_score)
            .collect();
        order.sort_by_key(|&base| std::cmp::Reverse(scores[usize::from(base)]));
        order
    }

    fn pick_scratch_pair(
        scores_25: &[i64; 32],
        scores_26: &[i64; 32],
        max_base: u8,
        exclude_mask: u32,
    ) -> [Option<u8>; 2] {
        let top_25 = Self::rank_scores(scores_25, max_base, 1, exclude_mask);
        let top_26 = Self::rank_scores(scores_26, max_base, 1, exclude_mask);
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
        len: usize,
        slots: [Option<(u8, u8)>; MAX_SHADOWS],
        shared_mask: u8,
        ch_preserved: &Channel,
        scratch_channels: &[Option<Channel>; 2],
    ) -> Self {
        let (mut hoist, mut load, mut usable) = (vec![0u8; len], vec![0u8; len], vec![0u8; len]);
        for pos in 0..len {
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
                    usable[pos] |= 1 << k;
                    if ch.fresh[pos] & bit == 0 {
                        load[pos] |= 1 << k;
                    }
                }
            }
        }
        Self {
            slots,
            shared_mask,
            hoist,
            load,
            usable,
            shared_reads: Vec::new(),
            position: 0,
        }
    }

    fn plan_scratch(
        cfg: &Cfg<'_>,
        uses: &[u32],
        clobber_masks: &[u8],
        assigned_bases: u32,
        slots: &mut [Option<(u8, u8)>; MAX_SHADOWS],
    ) -> (u8, [Option<Channel>; 2]) {
        let ch_25 = cfg.scratch_channel(uses, clobber_masks, analysis::CLOBBER_X25);
        let ch_26 = cfg.scratch_channel(uses, clobber_masks, analysis::CLOBBER_X26);
        let pair =
            Self::pick_scratch_pair(&ch_25.scores, &ch_26.scores, cfg.max_base, assigned_bases);
        let mut shared_mask = 0u8;
        for (offset, (base, &carrier)) in pair.into_iter().zip(&X64_SCRATCH_REGISTERS).enumerate() {
            if let Some(base) = base {
                slots[2 + offset] = Some((base, carrier));
                shared_mask |= 1 << (2 + offset);
            }
        }
        (shared_mask, [Some(ch_25), Some(ch_26)])
    }

    /// `entries` 是前驱之外还能从产物外进入的 guest PC（区域入口、调用续点、
    /// 原子续点）；影子在那里视为未装入（序言循环头除外）。
    #[expect(
        clippy::too_many_arguments,
        reason = "影子规划一次接收来源、入口/目标集、别名表、标志计划与编译目标，避免二次分析"
    )]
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
    ) -> Self {
        let (carriers, min_score, max_base) = match isa {
            Isa::X64 => (&X64_REGISTERS[..], 1i64, 16u8),
            Isa::A64 if aliases.is_exclusive() || aliases.free_gprs().is_empty() => {
                return Self::default();
            }
            Isa::A64 => (
                &aliases.free_gprs()[..aliases.free_gprs().len().min(2)],
                A64_MIN_SCORE,
                31u8,
            ),
        };
        let uses: Vec<u32> = instructions
            .iter()
            .map(|i| analysis::uses(isa, &i.operation, aliases))
            .collect();
        if uses.iter().all(|&set| set == 0) {
            return Self::default();
        }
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
        let cfg = Cfg {
            len: instructions.len(),
            entries,
            index: &index,
            writes: &writes,
            successors: &successors,
            loops: &loops,
            weights: &weights,
            max_base,
        };
        let ch_preserved = cfg.analyze_channel(uses.clone(), None);
        let primary = Self::rank_scores(&ch_preserved.scores, max_base, min_score, 0);
        let mut slots = [None; MAX_SHADOWS];
        let mut assigned_bases = 0u32;
        for (k, (base, &carrier)) in primary.into_iter().zip(carriers).enumerate() {
            slots[k] = Some((base, carrier));
            assigned_bases |= 1 << base;
        }
        let (shared_mask, scratch_channels) =
            if isa == Isa::X64 && allow_scratch && slots[0].is_some() && slots[1].is_some() {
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
                        )
                    })
                    .collect();
                Self::plan_scratch(&cfg, &uses, &clobbers, assigned_bases, &mut slots)
            } else {
                (0, [None, None])
            };
        if slots.iter().all(Option::is_none) {
            return Self::default();
        }
        Self::build_plan(
            instructions.len(),
            slots,
            shared_mask,
            &ch_preserved,
            &scratch_channels,
        )
    }

    /// 发射后的机器码中，专用槽全部读取点与共享槽记录的影子读点之前，影子均已在所有路径上
    /// 装入且未被改写。
    pub(super) fn verify(&self, code: &[u8], entries: &[u32]) -> bool {
        let regs = self.slots.map(|slot| slot.map(|(_, r)| r));
        let words: Vec<u32> = code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        let effects: Vec<_> = words
            .iter()
            .map(|&word| machine::effect(word, &regs))
            .collect();
        let active = self.pairs().fold(0u8, |mask, (k, _, _)| mask | 1 << k);
        let dedicated = active & !self.shared_mask;
        let mut state: Vec<Option<u8>> = vec![None; words.len()];
        let mut pending = Vec::new();
        let meet = |state: &mut Vec<Option<u8>>, pending: &mut Vec<usize>, at: i64, valid: u8| {
            let Some(slot) = usize::try_from(at).ok().and_then(|at| state.get_mut(at)) else {
                return;
            };
            let next = slot.map_or(valid, |old| old & valid);
            if *slot != Some(next) {
                *slot = Some(next);
                pending.push(at as usize);
            }
        };
        for &entry in entries {
            meet(&mut state, &mut pending, i64::from(entry / 4), 0);
        }
        for (position, effect) in effects.iter().enumerate() {
            if let Some(offset) = effect.address {
                meet(&mut state, &mut pending, position as i64 + offset / 4, 0);
            }
        }
        while let Some(position) = pending.pop() {
            let effect = effects[position];
            let mut valid = state[position].expect("reached word");
            if (effect.reads & dedicated) & !valid != 0 {
                return false;
            }
            for (k, base, register) in self.pairs() {
                if words[position] == Self::load_word(base, register) {
                    valid |= 1 << k;
                } else if effect.writes & (1 << base | 1 << register) != 0 {
                    valid &= !(1 << k);
                }
            }
            if effect.falls_through {
                meet(&mut state, &mut pending, position as i64 + 1, valid);
            }
            if let Some(offset) = effect.branch {
                let target = position as i64 + offset / 4;
                meet(&mut state, &mut pending, target, valid);
            }
        }
        for &(word, mask) in &self.shared_reads {
            let Some(&reached) = state.get(word as usize) else {
                return false;
            };
            if let Some(valid) = reached
                && mask & !(valid & active) != 0
            {
                return false;
            }
        }
        true
    }
}

impl Compiler {
    /// 访存地址的影子原生寄存器；只在规划允许本指令使用该影子时给出。
    /// 若返回共享暂存槽（`x25`/`x26`），同步登记当前字偏移供 `Shadows::verify` 核对必达。
    pub(super) fn shadow_of(&mut self, address: &Address) -> Option<u8> {
        let base = analysis::candidate(self.isa, address, &self.aliases)?;
        let pos = self.shadows.position;
        let usable = self.shadows.usable.get(pos).copied().unwrap_or(0);
        let (slot, register) = self.shadows.pairs().find_map(|(k, shadowed, register)| {
            (shadowed == base && usable & (1 << k) != 0).then_some((k, register))
        })?;
        let bit = 1u8 << slot;
        if self.shadows.shared_mask & bit != 0 {
            self.shadows
                .shared_reads
                .push(((self.code.offset().0 / 4) as u32, bit));
        }
        Some(register)
    }

    /// 循环头标签前：在前驱完成、循环头对齐填充与标签绑定之前，一次性装入循环不变量
    /// 影子。位于循环头 `pc` 的恢复点内，异步中断时从循环头重入。
    pub(super) fn shadow_hoist(&mut self, position: usize, pc: u64) {
        let hoist = self.shadows.hoist.get(position).copied().unwrap_or(0);
        if hoist == 0 {
            return;
        }
        self.checkpoint(Pc::Guest(pc), 0, false);
        let Self { shadows, code, .. } = self;
        for (_, base, register) in shadows.pairs().filter(|(k, _, _)| hoist & (1 << k) != 0) {
            code.push_u32(Shadows::load_word(base, register));
        }
    }

    /// 指令开头：装入本指令要用、此刻可能过期的影子。位于指令开头的恢复点内，
    /// 被打断时整条指令重做。
    pub(super) fn shadow_load(&mut self, position: usize) {
        let Self { shadows, code, .. } = self;
        shadows.position = position;
        let load = shadows.load.get(position).copied().unwrap_or(0);
        for (_, base, register) in shadows.pairs().filter(|(k, _, _)| load & (1 << k) != 0) {
            code.push_u32(Shadows::load_word(base, register));
        }
    }
}
