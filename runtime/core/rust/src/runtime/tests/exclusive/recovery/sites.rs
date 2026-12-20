//! 从真实指令编码识别提交边界，不用恢复器的 state_points 作 PC 答案。
use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) enum Phase {
    Initial,
    BeforeLoad,
    AfterLoad,
    BeforeOrr,
    AfterOrr,
    BeforeStore,
    AfterStore,
    Finished,
}

pub(super) struct Sites {
    load: usize,
    orr: usize,
    store: usize,
    prologue_end: Option<usize>,
    epilogue_start: Option<usize>,
    return_start: usize,
}

impl Sites {
    pub fn new(artifact: &Artifact, scenario: Scenario) -> Self {
        let words: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| u32::from_le_bytes(*bytes))
            .collect();
        let one = |predicate: fn(u32) -> bool| {
            let offsets: Vec<_> = words
                .iter()
                .enumerate()
                .filter_map(|(index, word)| predicate(*word).then_some(index * 4))
                .collect();
            assert_eq!(
                offsets.len(),
                1,
                "ambiguous native instruction: {offsets:?}"
            );
            offsets[0]
        };
        let load = one(|word| word & 0xffff_7c00 == 0xc85f_7c00);
        let store = one(|word| word & 0xffe0_7c00 == 0xc800_7c00);
        let orr = one(|word| {
            word & 0xffe0_fc00 == 0xaa00_0000 && (word >> 5) & 31 != 31 && (word >> 16) & 31 != 31
        });
        let prologue_end = match scenario {
            Scenario::Gpr | Scenario::Stack => Some(load - 4),
            Scenario::Middle => Some(
                words
                    .iter()
                    .position(|word| word & 0xfc00_0000 == 0x1400_0000)
                    .unwrap()
                    * 4,
            ),
            Scenario::Vectors => None,
        };
        let epilogue_start = match scenario {
            Scenario::Gpr | Scenario::Stack => Some(one(|word| word >> 24 == 0x35) + 4),
            Scenario::Vectors => Some(one(|word| word == 0xaa1f_03df) + 4),
            Scenario::Middle => None,
        };
        if scenario == Scenario::Vectors {
            for opcode in [0x4e08_3c00, 0x4e08_1c00] {
                assert!(words.iter().any(|word| word & 0xffef_fc00 == opcode));
            }
        }
        Self {
            load,
            orr,
            store,
            prologue_end,
            epilogue_start,
            return_start: artifact.code().len() - 8,
        }
    }

    pub fn phase(&self, offset: usize) -> Option<Phase> {
        if offset == self.load {
            Some(Phase::BeforeLoad)
        } else if offset == self.load + 4 {
            Some(Phase::AfterLoad)
        } else if offset == self.orr {
            Some(Phase::BeforeOrr)
        } else if offset == self.orr + 4 {
            Some(Phase::AfterOrr)
        } else if offset == self.store {
            Some(Phase::BeforeStore)
        } else if offset == self.store + 4 {
            Some(Phase::AfterStore)
        } else if self.prologue_end.is_some_and(|end| offset <= end) {
            Some(Phase::Initial)
        } else if offset >= self.return_start
            || self.epilogue_start.is_some_and(|start| offset >= start)
        {
            Some(Phase::Finished)
        } else {
            None
        }
    }
}
