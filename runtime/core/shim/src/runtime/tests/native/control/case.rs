use super::*;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// 目标已在跳转表中。
    Hit,
    /// 目标在读者进入调用方之后才由另一线程发布并准入。
    Late,
    /// 目标未准入，查表回 Rust。
    Miss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Segment {
    /// 调用方 BL 出口的内联查表（从读表根到 BR）。
    Exit,
    /// 目标产物入口第一词。
    Entry,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub mode: Mode,
    pub segment: Segment,
    pub offset: u64,
}

impl Case {
    pub fn parse(value: &str) -> Self {
        let parts: Vec<_> = value.split(':').collect();
        assert_eq!(parts.len(), 3);
        Self {
            mode: match parts[0] {
                "Hit" => Mode::Hit,
                "Late" => Mode::Late,
                "Miss" => Mode::Miss,
                _ => panic!("unknown native-control mode"),
            },
            segment: match parts[1] {
                "Exit" => Segment::Exit,
                "Entry" => Segment::Entry,
                _ => panic!("unknown native-control segment"),
            },
            offset: parts[2].parse().unwrap(),
        }
    }

    pub fn key(self) -> String {
        format!("{:?}:{:?}:{}", self.mode, self.segment, self.offset)
    }

    /// 调用方产物内出口的字节范围：常数单字 `B` 槽，或动态查表至 `BR x17`。
    pub fn exit(caller: &Artifact) -> Range<u64> {
        if let Some(slot) = caller.exit_slots().iter().find(|slot| {
            slot.pc == CALLEE && matches!(slot.kind, crate::backend::ExitSlotKind::Branch { .. })
        }) {
            let start = u64::from(slot.offset);
            return start..start + 4;
        }
        let lookup = 0xf940_0000 | ((Frame::LOOKUP / 8) << 10) | (28 << 5) | 17;
        let table = 0xf940_0000 | ((Frame::TABLES / 8) << 10) | (28 << 5) | 17;
        let words: Vec<_> = caller
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| u32::from_le_bytes(*bytes))
            .collect();
        let start = words
            .iter()
            .position(|&word| word == lookup || word == table)
            .unwrap();
        let end = start
            + words[start..]
                .iter()
                .position(|&word| word == 0xd61f_0220)
                .unwrap();
        start as u64 * 4..(end as u64 + 1) * 4
    }

    pub fn range(self, caller: &Artifact) -> Range<u64> {
        match self.segment {
            Segment::Exit => Self::exit(caller),
            Segment::Entry => 0..4,
        }
    }

    pub fn leave() -> u64 {
        asm::transition_ranges()[1].1
    }

    pub fn capture(self, suffix: &str, data: impl std::fmt::Display) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let path = std::path::Path::new(&directory).join(format!(
                "native-control-{}-{}.{}",
                std::process::id(),
                self.key().replace(':', "-"),
                suffix
            ));
            std::fs::write(path, data.to_string()).unwrap();
        }
    }
}
