//! 块的源码范围:普通块止于第一处控制边界,有界独占区间按可达路径成组发射。
#![forbid(unsafe_code)]

use super::*;
use std::borrow::Cow;

/// 一份源码快照对应一份按需解码及控制流分析；发射不再重复解码。
pub(crate) struct DecodedBlock<'a> {
    pub(super) pc: GuestPc,
    words: Cow<'a, [u32]>,
    decoded: Vec<Option<Decoded>>,
    pub(super) region: SourceRegion,
    #[cfg(test)]
    pub(super) decode_count: usize,
}

impl<'a> DecodedBlock<'a> {
    pub(crate) fn new(pc: GuestPc, words: impl Into<Cow<'a, [u32]>>) -> Self {
        let mut block = Self {
            pc,
            words: words.into(),
            decoded: Vec::new(),
            region: SourceRegion::default(),
            #[cfg(test)]
            decode_count: 0,
        };
        if pc.0 & 3 == 0 {
            block.region = block.analyze();
        }
        block
    }

    pub(crate) fn words(&self) -> &[u32] {
        &self.words[..self.region.length]
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn available_words(&self) -> usize {
        self.words.len()
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn required_words(&self) -> Option<usize> {
        self.region.required_words
    }

    /// 扩取也可能读到已变更的前缀，只保留字节仍相同的解码。
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn replace(&mut self, words: Vec<u32>) {
        let prefix = self
            .words
            .iter()
            .zip(&words)
            .take_while(|(a, b)| a == b)
            .count();
        self.decoded.truncate(prefix);
        self.words = Cow::Owned(words);
        self.region = self.analyze();
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn truncate(&mut self, length: usize) {
        self.words.to_mut().truncate(length);
        self.decoded.truncate(length);
        self.region = self.analyze();
    }

    pub(crate) fn compile(
        &self,
        entry: EntryContract,
        geometry: Geometry,
        check_source: bool,
    ) -> Result<Emission, CompileError> {
        super::compile_impl(self, entry, geometry, check_source, CodeTier::Plain)
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn has_backward_condition(&self) -> bool {
        if self.region.exclusive || self.region.length == 0 {
            return false;
        }
        match self.instruction(self.region.length - 1).action {
            Action::Branch(
                Branch::Condition {
                    target,
                    condition: 0..=13,
                }
                | Branch::Compare { target, .. }
                | Branch::Test { target, .. },
            ) => target < self.pc.0,
            _ => false,
        }
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn profiling_eligible(&self) -> bool {
        if self.region.exclusive || self.region.length == 0 {
            return false;
        }
        match self.instruction(self.region.length - 1).action {
            Action::Branch(
                Branch::Direct { link: true, .. } | Branch::Indirect { link: true, .. },
            ) => true,
            Action::Branch(Branch::Indirect {
                reg,
                link: false,
                returning: false,
            }) => {
                let facts = (0..self.region.length - 1).fold([None; 31], |facts, index| {
                    super::constants::transfer(facts, self.instruction(index))
                });
                !facts
                    .get(reg.index() as usize)
                    .copied()
                    .flatten()
                    .is_some_and(|known| known.relative && known.value & 3 == 0)
            }
            _ => false,
        }
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn compile_profiled(
        &self,
        entry: EntryContract,
        geometry: Geometry,
        check_source: bool,
    ) -> Result<Emission, CompileError> {
        let tier = if self.profiling_eligible() {
            CodeTier::Profiling
        } else {
            CodeTier::Plain
        };
        super::compile_impl(self, entry, geometry, check_source, tier)
    }

    pub(super) fn instruction(&self, index: usize) -> &Decoded {
        self.decoded[index].as_ref().expect("可达源码已解码")
    }

    fn decode(&mut self, index: usize) -> &Decoded {
        if self.decoded.len() <= index {
            self.decoded.resize_with(index + 1, || None);
        }
        if self.decoded[index].is_none() {
            self.decoded[index] =
                Some(isa::decode(self.words[index], self.pc.0 + index as u64 * 4));
            #[cfg(test)]
            {
                self.decode_count += 1;
            }
        }
        self.instruction(index)
    }
}

/// 将有界的独占区间一起发射,避免条件分支的块尾落槽打断硬件
/// reservation。普通块仍在第一处控制边界结束。
#[derive(Default)]
pub(super) struct SourceRegion {
    pub(super) length: usize,
    pub(super) reachable: BTreeSet<usize>,
    pub(super) exclusive: bool,
    pub(super) resolved: BTreeMap<usize, u64>,
    pub(super) required_words: Option<usize>,
}
impl DecodedBlock<'_> {
    fn analyze(&mut self) -> SourceRegion {
        let pc = self.pc;
        let first = (0..self.words.len())
            .position(|index| ends_block(&self.decode(index).action))
            .map_or(self.words.len(), |index| index + 1);
        let ordinary = || SourceRegion {
            length: first,
            reachable: (0..first).collect(),
            exclusive: false,
            resolved: BTreeMap::new(),
            required_words: None,
        };
        let load = (0..first).find(|&index| {
            matches!(
                self.decode(index).action,
                Action::Memory(memory) if memory.atomic == Atomic::LoadExclusive
            )
        });
        let Some(load) = load else { return ordinary() };
        let mut visited: BTreeSet<usize> = (0..load).collect();
        let mut initial = [None; 31];
        for index in 0..load {
            initial = super::constants::transfer(initial, self.decode(index));
        }
        let mut pending = vec![(load, initial)];
        let mut facts: BTreeMap<usize, super::constants::Facts> = BTreeMap::new();
        let mut resolved = BTreeMap::new();
        let mut unresolved = BTreeSet::new();
        let mut found_store = false;
        let mut incomplete = false;
        let mut required_words = None;
        while let Some((index, incoming)) = pending.pop() {
            if index >= self.words.len() {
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
            let instruction = self.decode(index);
            let action = instruction.action;
            let output = super::constants::transfer(input, instruction);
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
