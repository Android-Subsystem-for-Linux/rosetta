use super::*;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Hit,
    Epoch,
    TagMiss,
    GuardMiss,
    ReturnGuardMiss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Segment {
    Helper,
    Compare,
    Prefix,
    PendingPrefix,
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
                "Epoch" => Mode::Epoch,
                "TagMiss" => Mode::TagMiss,
                "GuardMiss" => Mode::GuardMiss,
                "ReturnGuardMiss" => Mode::ReturnGuardMiss,
                _ => panic!("unknown native-control mode"),
            },
            segment: match parts[1] {
                "Helper" => Segment::Helper,
                "Compare" => Segment::Compare,
                "Prefix" => Segment::Prefix,
                "PendingPrefix" => Segment::PendingPrefix,
                _ => panic!("unknown native-control segment"),
            },
            offset: parts[2].parse().unwrap(),
        }
    }

    pub fn key(self) -> String {
        format!("{:?}:{:?}:{}", self.mode, self.segment, self.offset)
    }

    pub fn range(self) -> Range<u64> {
        match self.segment {
            Segment::Helper => Self::helper(),
            Segment::Compare => Self::compare(),
            Segment::Prefix | Segment::PendingPrefix => {
                let target = Program::target();
                0..target.code().len() as u64 - u64::from(target.chain_offset().unwrap())
            }
        }
    }

    pub fn helper() -> Range<u64> {
        unsafe extern "C" {
            fn shim_native_dispatch_end();
        }
        asm::dispatch_address()..shim_native_dispatch_end as *const () as u64
    }

    pub fn compare() -> Range<u64> {
        asm::shim_source_compare as *const () as u64..asm::shim_source_probe as *const () as u64
    }

    pub fn source_load_offsets() -> [u64; 3] {
        unsafe extern "C" {
            fn shim_source_load16();
            fn shim_source_load8();
            fn shim_source_load4();
        }
        let range = Self::compare();
        [
            shim_source_load16 as *const () as u64,
            shim_source_load8 as *const () as u64,
            shim_source_load4 as *const () as u64,
        ]
        .map(|pc| {
            assert!(range.contains(&pc));
            pc - range.start
        })
    }

    pub fn leave() -> u64 {
        asm::transition_ranges()[1].1
    }

    pub fn words(range: Range<u64>) -> &'static [u32] {
        assert!(range.start.is_multiple_of(4) && range.end.is_multiple_of(4));
        // The current executable owns its immutable original ELF text for the
        // whole test process. This view is inspected, never copied/executed.
        unsafe {
            std::slice::from_raw_parts(
                range.start as *const u32,
                ((range.end - range.start) / 4) as usize,
            )
        }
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
