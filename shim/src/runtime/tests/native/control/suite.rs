use super::*;
use crate::state::NativeControl;

impl Case {
    fn word(mode: Mode, segment: Segment, mask: u32, value: u32) -> Self {
        let range = match segment {
            Segment::Helper => Self::helper(),
            Segment::Compare => Self::compare(),
            _ => unreachable!("fixed ELF text selector"),
        };
        let index = Self::words(range)
            .iter()
            .position(|word| word & mask == value)
            .unwrap();
        Self {
            mode,
            segment,
            offset: index as u64 * 4,
        }
    }

    pub fn smoke() -> Vec<Self> {
        let make = |mode, segment, offset| Self {
            mode,
            segment,
            offset,
        };
        // STR x1,[x0] publishes the owner; the first LDP x0,x1,[x16,#scratch]
        // is the hit restore, LDR x17,[x28,#ENTRY] the shared miss path.
        let owner = Self::word(Mode::Hit, Segment::Helper, u32::MAX, 0xf900_0001);
        let scratch = (NativeControl::SCRATCH / 8) as u32;
        let restore = Self::word(
            Mode::Hit,
            Segment::Helper,
            u32::MAX,
            0xa940_0000 | (scratch << 15) | (1 << 10) | (16 << 5),
        );
        let entry = 0xf940_0000 | ((Frame::ENTRY / 8) << 10) | (28 << 5) | 17;
        let miss = Self::word(Mode::TagMiss, Segment::Helper, u32::MAX, entry);
        let sync = Self::word(Mode::Epoch, Segment::Helper, u32::MAX, 0xd503_3fdf);
        let [load16, load8, load4] = Self::source_load_offsets();
        let target = Program::target();
        let store = Program::exit_store(&target);
        vec![
            make(Mode::Hit, Segment::Helper, 0),
            make(Mode::Hit, Segment::Helper, 4), // x0/x1 spilled, slot not read.
            // The first hit of a session takes the full source check.
            Self::word(Mode::Hit, Segment::Helper, 0xfc00_0000, 0x9400_0000),
            owner,
            make(Mode::Hit, Segment::Helper, owner.offset + 4),
            restore,
            make(Mode::Hit, Segment::Helper, restore.offset + 4),
            make(Mode::Hit, Segment::Compare, load16),
            make(Mode::Hit, Segment::Compare, load8),
            make(Mode::Hit, Segment::Compare, load4),
            sync,
            make(Mode::Epoch, Segment::Helper, sync.offset + 4),
            make(Mode::Hit, Segment::Prefix, store - 16),
            make(Mode::Hit, Segment::Prefix, store - 8),
            make(Mode::Hit, Segment::PendingPrefix, store),
            make(Mode::Hit, Segment::PendingPrefix, store + 4),
            miss,
            make(Mode::GuardMiss, Segment::Helper, miss.offset),
            make(Mode::ReturnGuardMiss, Segment::Helper, miss.offset),
            // Last helper word: the failed source check rejoining the miss path.
            make(
                Mode::GuardMiss,
                Segment::Helper,
                Self::helper().end - Self::helper().start - 4,
            ),
        ]
    }

    pub fn all() -> Vec<Self> {
        let mut cases = Vec::new();
        for (mode, segment) in [
            (Mode::Hit, Segment::Helper),
            (Mode::Hit, Segment::Compare),
            (Mode::Epoch, Segment::Helper),
            (Mode::TagMiss, Segment::Helper),
            (Mode::GuardMiss, Segment::Helper),
            (Mode::GuardMiss, Segment::Compare),
            (Mode::ReturnGuardMiss, Segment::Helper),
            (Mode::ReturnGuardMiss, Segment::Compare),
            (Mode::Hit, Segment::Prefix),
            (Mode::Hit, Segment::PendingPrefix),
        ] {
            let case = Self {
                mode,
                segment,
                offset: 0,
            };
            let range = case.range();
            let start = if segment == Segment::PendingPrefix {
                Program::exit_store(&Program::target()) - 4
            } else {
                0
            };
            cases.extend(
                (start..range.end - range.start)
                    .step_by(4)
                    .map(|offset| Self {
                        mode,
                        segment,
                        offset,
                    }),
            );
        }
        cases
    }
}
