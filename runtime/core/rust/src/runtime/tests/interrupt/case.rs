use super::*;

mod source;
mod state;
mod suite;

pub(super) const DIT: u64 = 1 << 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Segment {
    Entry,
    Leave,
    Artifact,
    DitPrefix,
    DitLeave,
}

impl Segment {
    pub fn range_index(self) -> Option<usize> {
        match self {
            Self::Entry => Some(0),
            Self::Leave => Some(1),
            Self::Artifact => None,
            Self::DitPrefix => Some(2),
            Self::DitLeave => Some(3),
        }
    }

    pub fn is_entry(self) -> bool {
        matches!(self, Self::Entry | Self::DitPrefix)
    }

    pub fn is_leave(self) -> bool {
        matches!(self, Self::Leave | Self::DitLeave)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Plain,
    Dit { host: bool, guest: bool },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub isa: Isa,
    pub segment: Segment,
    pub offset: u64,
    pub mode: Mode,
}

impl Case {
    pub fn parse(text: &str) -> Self {
        let fields: Vec<_> = text.split(':').collect();
        assert_eq!(fields.len(), 6);
        let isa = match fields[0] {
            "A64" => Isa::A64,
            "X64" => Isa::X64,
            _ => panic!("unknown ISA"),
        };
        let segment = match fields[1] {
            "Entry" => Segment::Entry,
            "Leave" => Segment::Leave,
            "Artifact" => Segment::Artifact,
            "DitPrefix" => Segment::DitPrefix,
            "DitLeave" => Segment::DitLeave,
            _ => panic!("unknown transition"),
        };
        let bit = |value| match value {
            "0" => false,
            "1" => true,
            _ => panic!("unknown DIT bit"),
        };
        let (host, guest) = (bit(fields[4]), bit(fields[5]));
        let mode = match fields[3] {
            "Plain" => {
                assert!(!host && !guest);
                assert!(!matches!(segment, Segment::DitPrefix | Segment::DitLeave));
                Mode::Plain
            }
            "Dit" => {
                assert_eq!(isa, Isa::A64);
                Mode::Dit { host, guest }
            }
            _ => panic!("unknown native mode"),
        };
        Self {
            isa,
            segment,
            offset: fields[2].parse().unwrap(),
            mode,
        }
    }

    pub fn key(self) -> String {
        let (mode, host, guest) = match self.mode {
            Mode::Plain => ("Plain", false, false),
            Mode::Dit { host, guest } => ("Dit", host, guest),
        };
        format!(
            "{:?}:{:?}:{}:{mode}:{}:{}",
            self.isa,
            self.segment,
            self.offset,
            u8::from(host),
            u8::from(guest)
        )
    }

    pub fn file_tag(self) -> String {
        self.key().replace(':', "-")
    }

    pub fn ranges() -> [(&'static str, u64, u64); 4] {
        let [entry, leave] = asm::transition_ranges();
        let [dit_prefix, dit_leave] = asm::dit_transition_ranges();
        [entry, leave, dit_prefix, dit_leave]
    }

    pub fn require_dit(self) {
        if matches!(self.mode, Mode::Dit { .. }) {
            Self::require_host_dit();
        }
    }

    pub fn require_host_dit() {
        let hwcap = unsafe { libc::getauxval(libc::AT_HWCAP) };
        assert_ne!(hwcap & libc::HWCAP_DIT, 0, "requires real kernel HWCAP_DIT");
    }
}
