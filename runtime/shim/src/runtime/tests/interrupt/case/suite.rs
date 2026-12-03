//! 普通覆盖集合保持原样；DIT 单独运行，不混入手机普通逐 PC 统计。
use super::*;

impl Case {
    pub fn smoke() -> Vec<Self> {
        let ranges = asm::transition_ranges();
        let mut cases = Vec::new();
        for isa in [Isa::A64, Isa::X64] {
            let entry = ranges[0].2 - ranges[0].1;
            let leave = ranges[1].2 - ranges[1].1;
            for (segment, offsets) in [
                (Segment::Entry, vec![0, (entry / 2) & !3, entry - 4]),
                (Segment::Leave, vec![0, leave - 4]),
                (Segment::Artifact, vec![0]),
            ] {
                for offset in offsets {
                    cases.push(Self {
                        isa,
                        segment,
                        offset,
                        mode: Mode::Plain,
                    });
                }
            }
        }
        cases
    }

    pub fn all() -> Vec<Self> {
        let mut cases = Vec::new();
        for isa in [Isa::A64, Isa::X64] {
            for (index, (_, start, end)) in asm::transition_ranges().into_iter().enumerate() {
                assert!(start < end && (end - start).is_multiple_of(4));
                let segment = if index == 0 {
                    Segment::Entry
                } else {
                    Segment::Leave
                };
                for offset in (0..end - start).step_by(4) {
                    cases.push(Self {
                        isa,
                        segment,
                        offset,
                        mode: Mode::Plain,
                    });
                }
            }
        }
        cases
    }

    pub fn dit_smoke() -> Vec<Self> {
        let ranges = Self::ranges();
        let mut cases = Vec::new();
        for host in [false, true] {
            for guest in [false, true] {
                let mode = Mode::Dit { host, guest };
                for segment in [Segment::DitPrefix, Segment::DitLeave] {
                    let (_, start, end) = ranges[segment.range_index().unwrap()];
                    assert!(start < end && (end - start).is_multiple_of(4));
                    for offset in (0..end - start).step_by(4) {
                        cases.push(Self {
                            isa: Isa::A64,
                            segment,
                            offset,
                            mode,
                        });
                    }
                }
                for (segment, offset) in [
                    (Segment::Entry, ranges[0].2 - ranges[0].1 - 4),
                    (Segment::Leave, ranges[1].2 - ranges[1].1 - 4),
                    (Segment::Artifact, 0),
                ] {
                    cases.push(Self {
                        isa: Isa::A64,
                        segment,
                        offset,
                        mode,
                    });
                }
            }
        }
        cases
    }
}
