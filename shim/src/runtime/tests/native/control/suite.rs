use super::*;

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
        let owner = Self::word(Mode::Hit, Segment::Helper, 0xffff_fc00, 0xc89f_fc00);
        let restore = Self::word(Mode::Hit, Segment::Helper, u32::MAX, 0xf940_2be0);
        let sync = Self::word(Mode::Epoch, Segment::Helper, u32::MAX, 0xd503_3fdf);
        let [load16, load8, load4] = Self::source_load_offsets();
        let target = Program::target();
        let store = Program::exit_store(&target);
        vec![
            make(Mode::Hit, Segment::Helper, 0),
            make(Mode::Hit, Segment::Helper, 12), // partly spilled GP bank.
            Self::word(Mode::Hit, Segment::Helper, 0xfc00_0000, 0x9400_0000),
            owner,
            make(Mode::Hit, Segment::Helper, owner.offset + 4),
            restore,
            make(
                Mode::Hit,
                Segment::Helper,
                Self::helper().end - Self::helper().start - 4,
            ),
            make(Mode::Hit, Segment::Compare, load16),
            make(Mode::Hit, Segment::Compare, load8),
            make(Mode::Hit, Segment::Compare, load4),
            sync,
            make(Mode::Epoch, Segment::Helper, sync.offset + 4),
            make(Mode::Hit, Segment::Prefix, store - 16),
            make(Mode::Hit, Segment::Prefix, store - 8),
            make(Mode::Hit, Segment::PendingPrefix, store),
            make(Mode::Hit, Segment::PendingPrefix, store + 4),
            make(Mode::TagMiss, Segment::Helper, restore.offset),
            make(Mode::GuardMiss, Segment::Helper, restore.offset),
            make(Mode::ReturnGuardMiss, Segment::Helper, restore.offset),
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
