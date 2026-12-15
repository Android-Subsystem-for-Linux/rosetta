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
use crate::{ir::*, source::Isa};
use dynasmrt::DynasmApi;

pub(super) const MAX_SHADOWS: usize = 4;
const X64_REGISTERS: [u8; 2] = [29, 30];
/// A64 借用空闲 GPR 需在区域入口/出口各做一次 Frame 存/取，而直线段已有 `x16` 基址复用；
/// 阈值取 8（等价于至少 1 次循环体命中 `weight=8`），避免直线段为省一次 `x16` 加法引入存取开销。
const A64_MIN_SCORE: i64 = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Shadows {
    /// 第 k 项是 `(shadowed_base_hw, shadow_carrier_hw)`。
    slots: [Option<(u8, u8)>; MAX_SHADOWS],
    /// 每条指令开头需要装入的影子（位 k）。
    load: Vec<u8>,
    /// 每条指令的访存可以使用的影子（位 k）：开头已有效或刚装入。
    usable: Vec<u8>,
    /// 正在发射的指令下标。
    position: usize,
}

impl Shadows {
    pub(super) fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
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

    /// `entries` 是前驱之外还能从产物外进入的 guest PC（区域入口、调用续点、
    /// 原子续点）；影子在那里视为未装入。
    pub(super) fn plan(
        isa: Isa,
        instructions: &[Instruction],
        entries: &[u64],
        continuations: &[u64],
        aliases: &Aliases,
    ) -> Self {
        let (carriers, min_score, max_base) = match isa {
            Isa::X64 => (&X64_REGISTERS[..], 1i64, 16u8),
            Isa::A64 => {
                if aliases.is_exclusive() || aliases.free_gprs().is_empty() {
                    return Self::default();
                }
                let take = aliases.free_gprs().len().min(2);
                (&aliases.free_gprs()[..take], A64_MIN_SCORE, 31u8)
            }
        };
        let uses: Vec<u32> = instructions
            .iter()
            .map(|instruction| analysis::uses(isa, &instruction.operation, aliases))
            .collect();
        if uses.iter().all(|&set| set == 0) {
            return Self::default();
        }
        let index: analysis::Index = instructions
            .iter()
            .enumerate()
            .map(|(position, instruction)| (instruction.pc, position))
            .collect();
        let writes: Vec<u32> = instructions
            .iter()
            .map(|instruction| analysis::writes(isa, &instruction.operation, aliases))
            .collect();
        let successors: Vec<[Option<usize>; 2]> = instructions
            .iter()
            .map(|instruction| analysis::successors(isa, instruction, &index, continuations))
            .collect();
        // 前向必达：指令开头某基址的影子有效，当且仅当所有前驱结束时都有效。
        let mut fresh = vec![u32::MAX; instructions.len()];
        for pc in entries {
            if let Some(&position) = index.get(pc) {
                fresh[position] = 0;
            }
        }
        let mut pending: Vec<usize> = (0..instructions.len()).rev().collect();
        while let Some(position) = pending.pop() {
            let out = (fresh[position] | uses[position]) & !writes[position];
            for &next in successors[position].iter().flatten() {
                let merged = fresh[next] & out;
                if merged != fresh[next] {
                    fresh[next] = merged;
                    pending.push(next);
                }
            }
        }
        let weights = analysis::weights(&successors);
        let mut score = [0i64; 32];
        for (position, weight) in weights.iter().enumerate() {
            let saved = uses[position] & fresh[position];
            for (base, value) in score.iter_mut().enumerate().take(usize::from(max_base)) {
                if saved & (1 << base) != 0 {
                    *value += weight;
                }
            }
        }
        let mut order: Vec<u8> = (0..max_base)
            .filter(|&base| score[usize::from(base)] >= min_score)
            .collect();
        order.sort_by_key(|&base| std::cmp::Reverse(score[usize::from(base)]));
        let mut slots = [None; MAX_SHADOWS];
        for (k, (base, &carrier)) in order.into_iter().zip(carriers).enumerate() {
            slots[k] = Some((base, carrier));
        }
        if slots.iter().all(Option::is_none) {
            return Self::default();
        }
        let mask = |set: u32| {
            slots.iter().enumerate().fold(0u8, |bits, (k, slot)| {
                if let Some((base, _)) = slot
                    && set & (1 << base) != 0
                {
                    bits | (1 << k)
                } else {
                    bits
                }
            })
        };
        let load = (0..instructions.len())
            .map(|position| mask(uses[position] & !fresh[position]))
            .collect();
        let usable = uses.iter().map(|&set| mask(set)).collect();
        Self {
            slots,
            load,
            usable,
            position: 0,
        }
    }

    /// 发射后的机器码中，每个读取影子的字之前影子都已在所有路径上装入且未被改写。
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
            if effect.reads & !(valid & active) != 0 {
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
                meet(
                    &mut state,
                    &mut pending,
                    position as i64 + offset / 4,
                    valid,
                );
            }
        }
        true
    }
}

impl Compiler {
    /// 访存地址的影子原生寄存器；只在规划允许本指令使用该影子时给出。
    pub(super) fn shadow_of(&self, address: &Address) -> Option<u8> {
        let base = analysis::candidate(self.isa, address, &self.aliases)?;
        let shadows = &self.shadows;
        let usable = shadows.usable.get(shadows.position).copied().unwrap_or(0);
        shadows.pairs().find_map(|(k, shadowed, register)| {
            (shadowed == base && usable & (1 << k) != 0).then_some(register)
        })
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
