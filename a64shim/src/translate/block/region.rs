//! 块的源码范围:普通块止于第一处控制边界,有界独占区间按可达路径成组发射。
#![forbid(unsafe_code)]

use super::*;

/// 将有界的独占区间一起发射,避免条件分支的块尾落槽打断硬件
/// reservation。普通块仍在第一处控制边界结束。
pub(super) struct SourceRegion {
    pub(super) length: usize,
    pub(super) reachable: BTreeSet<usize>,
    pub(super) exclusive: bool,
    pub(super) resolved: BTreeMap<usize, u64>,
    pub(super) required_words: Option<usize>,
}
pub(super) fn source_region(pc: GuestPc, words: &[u32]) -> SourceRegion {
    let first = words
        .iter()
        .enumerate()
        .position(|(index, word)| ends_block(&isa::decode(*word, pc.0 + index as u64 * 4).action))
        .map_or(words.len(), |index| index + 1);
    let ordinary = || SourceRegion {
        length: first,
        reachable: (0..first).collect(),
        exclusive: false,
        resolved: BTreeMap::new(),
        required_words: None,
    };
    let load = words[..first].iter().enumerate().position(|(index, word)| {
        matches!(
        isa::decode(*word,pc.0+index as u64*4).action,
        Action::Memory(memory) if memory.atomic==Atomic::LoadExclusive)
    });
    let Some(load) = load else { return ordinary() };
    let mut visited: BTreeSet<usize> = (0..load).collect();
    let mut initial = [None; 31];
    for (index, word) in words[..load].iter().enumerate() {
        initial = super::constants::transfer(initial, &isa::decode(*word, pc.0 + index as u64 * 4));
    }
    let mut pending = vec![(load, initial)];
    let mut facts: BTreeMap<usize, super::constants::Facts> = BTreeMap::new();
    let mut resolved = BTreeMap::new();
    let mut unresolved = BTreeSet::new();
    let mut found_store = false;
    let mut incomplete = false;
    let mut required_words = None;
    while let Some((index, incoming)) = pending.pop() {
        if index >= words.len() {
            incomplete = true;
            if let Some(required) = index.checked_add(1) {
                required_words =
                    Some(required_words.map_or(required, |old: usize| old.max(required)));
            }
            continue;
        }
        let input = if let Some(current) = facts.get_mut(&index) {
            if !super::constants::merge(current, incoming) {
                continue;
            }
            *current
        } else {
            facts.insert(index, incoming);
            incoming
        };
        visited.insert(index);
        let instruction = isa::decode(words[index], pc.0 + index as u64 * 4);
        let action = instruction.action;
        let output = super::constants::transfer(input, &instruction);
        let mut successor = |target: u64| {
            if let Some(delta) = target.checked_sub(pc.0) {
                if delta & 3 == 0 {
                    if let Ok(index) = usize::try_from(delta / 4) {
                        pending.push((index, output));
                    } else {
                        incomplete = true;
                    }
                }
            } else {
                incomplete = true;
            }
        };
        match action {
            Action::Memory(memory) if memory.atomic == Atomic::StoreExclusive => {
                found_store = true;
            }
            Action::Branch(Branch::Direct {
                target,
                link: false,
            }) => successor(target),
            Action::Branch(Branch::Condition {
                target,
                condition: 14..=15,
            }) => successor(target),
            Action::Branch(Branch::Indirect {
                reg, link: false, ..
            }) => {
                if let Some(known) = input
                    .get(reg.index() as usize)
                    .copied()
                    .flatten()
                    .filter(|known| known.relative)
                {
                    let target = known.value;
                    resolved.insert(index, target);
                    unresolved.remove(&index);
                    successor(target);
                } else {
                    resolved.remove(&index);
                    unresolved.insert(index);
                }
            }
            Action::Branch(
                Branch::Condition { target, .. }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => {
                successor(target);
                pending.push((index + 1, output));
            }
            Action::Branch(_)
            | Action::Syscall
            | Action::InstructionSync
            | Action::Reject(_)
            | Action::Cache {
                operation: CacheOp::Invalidate,
                ..
            } => {}
            _ => pending.push((index + 1, output)),
        }
    }
    if !found_store || !unresolved.is_empty() || incomplete {
        let mut region = ordinary();
        region.required_words = required_words;
        return region;
    }
    SourceRegion {
        length: visited.last().copied().unwrap_or(0) + 1,
        reachable: visited,
        exclusive: true,
        resolved,
        required_words: None,
    }
}

/// 形成有界可达区域,不把分支跳过的数据解释成指令。源码范围仍包括
/// 中间字节,因此磁盘键和失效依赖不会遗漏任何实际代码位置。
pub fn source_words(pc: GuestPc, words: &[u32]) -> usize {
    source_region(pc, words).length
}

/// 仅独占控制流请求更多源码。不能把当前缓冲区边界当成真实出口,
/// 尤其是一条条件路径已找到 STXR、另一条仍在下一页的情况。
pub fn required_source_words(pc: GuestPc, words: &[u32]) -> Option<usize> {
    source_region(pc, words).required_words
}

pub(super) fn ends_block(action: &Action) -> bool {
    matches!(
        action,
        Action::Branch(_)
            | Action::Syscall
            | Action::InstructionSync
            | Action::Reject(_)
            | Action::Cache {
                operation: CacheOp::Invalidate,
                ..
            }
    )
}

pub(super) fn loop_target(branch: Branch) -> Option<u64> {
    match branch {
        Branch::Direct {
            target,
            link: false,
        }
        | Branch::Condition { target, .. }
        | Branch::Compare { target, .. }
        | Branch::Test { target, .. } => Some(target),
        _ => None,
    }
}
pub(super) fn is_self_loop(pc: GuestPc, instructions: &[Decoded]) -> bool {
    let Some(last) = instructions.last() else {
        return false;
    };
    if !matches!(last.action,Action::Branch(branch) if loop_target(branch)==Some(pc.0)) {
        return false;
    }
    instructions[..instructions.len()-1].iter().all(|instruction|
        !ends_block(&instruction.action) && !matches!(instruction.action,Action::Memory(memory) if matches!(memory.atomic,Atomic::LoadExclusive|Atomic::StoreExclusive)))
}
