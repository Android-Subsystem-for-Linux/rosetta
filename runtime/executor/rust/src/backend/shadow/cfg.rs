//! 基址影子的自然循环识别与 IR 级前向必达分析（A64 / x64 / x86 共用）。
use super::analysis;
use crate::ir::Instruction;
use std::collections::BTreeSet;

/// 区域内唯一外部入口（序言或前驱落空）进入的自然循环：循环头 `header` 在标签之前
/// 提升循环不变量影子，回边落入标签之后，从而每轮循环零次装入。
pub(super) struct NaturalLoop {
    pub(super) header: usize,
    pub(super) body: Vec<usize>,
}

pub(super) struct Channel {
    pub(super) uses: Vec<u32>,
    pub(super) fresh: Vec<u32>,
    pub(super) hoist: Vec<u32>,
    pub(super) scores: [i64; 32],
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
pub(super) fn natural_loops(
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

pub(super) struct Cfg<'a> {
    pub(super) len: usize,
    pub(super) entries: &'a [u64],
    pub(super) index: &'a analysis::Index,
    pub(super) writes: &'a [u32],
    pub(super) successors: &'a [[Option<usize>; 2]],
    pub(super) loops: &'a [NaturalLoop],
    pub(super) weights: &'a [i64],
    pub(super) max_base: u8,
    /// `no_load[pos]` 为真时禁止在该指令开头触发按需装入（如融合比较窗口内部），但已有效影子仍可使用。
    pub(super) no_load: Option<&'a [bool]>,
    /// 命中有位移 32 位访存且在有序 TSO 下的额外加权掩码（每命中多省 1 条指令）。
    pub(super) bonus_uses: Option<&'a [u32]>,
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
            } else if self.no_load.is_some_and(|flags| flags[pos]) {
                f & !self.writes[pos]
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

    pub(super) fn analyze_channel(&self, uses: Vec<u32>, clobbers: Option<&[bool]>) -> Channel {
        let mut hoist_cand = vec![0u32; self.len];
        for lp in self.loops {
            if clobbers.is_some_and(|flags| lp.body.iter().any(|&pos| flags[pos]))
                || self.no_load.is_some_and(|flags| flags[lp.header])
            {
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
            let bonus = self.bonus_uses.map_or(0, |b| b[pos]) & saved;
            for (base, value) in scores[..limit].iter_mut().enumerate() {
                let bit = 1u32 << base;
                if saved & bit != 0 {
                    *value += if bonus & bit != 0 {
                        weight * 2
                    } else {
                        *weight
                    };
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

    pub(super) fn scratch_channel(&self, uses: &[u32], clobber_masks: &[u8], bit: u8) -> Channel {
        let clobbers: Vec<bool> = clobber_masks.iter().map(|&m| m & bit != 0).collect();
        let masked = uses
            .iter()
            .zip(&clobbers)
            .map(|(&set, &c)| if c { 0 } else { set })
            .collect();
        self.analyze_channel(masked, Some(&clobbers))
    }
}
