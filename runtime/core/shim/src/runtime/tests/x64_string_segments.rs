//! 字符串的 FS/GS 只作用于源，地址宽度只截断偏移；目的始终使用 ES 的零基址。
mod faults;
use super::x64_fixture::{
    Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
};
use super::*;
use crate::{ir::Tls, runtime::memory::Reservation};

const PC: u64 = 0x7000;
const SRC: u64 = 0x1013;
const DST: u64 = 0x8015;
const DATA: u64 = 0x1122_3344_5566_7788;
const ACCUMULATOR: u64 = 0xdead_beef_0123_4567;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Move,
    Load,
    Compare,
    Store,
    Scan,
}

impl Kind {
    fn source(self) -> bool {
        matches!(self, Self::Move | Self::Load | Self::Compare)
    }
    fn comparison(self) -> bool {
        matches!(self, Self::Compare | Self::Scan)
    }
    fn opcode(self, byte: bool) -> u8 {
        let opcode = match self {
            Self::Move => 0xa4,
            Self::Load => 0xac,
            Self::Compare => 0xa6,
            Self::Store => 0xaa,
            Self::Scan => 0xae,
        };
        opcode + u8::from(!byte)
    }
}

#[derive(Clone, Copy, Debug)]
struct Case {
    kind: Kind,
    width: usize,
    repeat: bool,
    address32: bool,
    backward: bool,
    segment: Tls,
}

impl Case {
    fn bytes(self) -> Vec<u8> {
        let mut bytes = vec![if self.segment == Tls::Fs { 0x64 } else { 0x65 }];
        if self.repeat {
            bytes.push(0xf3);
        }
        if self.address32 {
            bytes.push(0x67);
        }
        if self.width == 2 {
            bytes.push(0x66);
        }
        if self.width == 8 {
            bytes.push(0x48);
        }
        bytes.push(self.kind.opcode(self.width == 1));
        bytes
    }

    fn verify(self, fixture: &mut Fixture, count: usize) {
        let bytes = self.bytes();
        let code = fixture.code(PC, &bytes);
        let (mut actual, mut expected_memory) = self.prepare(fixture, count);
        let expected = self.expected(&actual, count, &mut expected_memory);
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected, "{self:?} count={count}");
        assert_eq!(fixture.bytes(), expected_memory, "{self:?} count={count}");
    }

    fn expected(self, before: &Frame, count: usize, memory: &mut [u8]) -> Frame {
        let mut expected = before.clone();
        let iterations = if self.repeat { count } else { 1 };
        let value = if self.segment == Tls::Fs { DATA } else { !DATA };
        let step = if self.backward {
            -(self.width as i64)
        } else {
            self.width as i64
        };
        let source = before.gpr[6] as u32 as u64;
        let destination = before.gpr[7] as u32 as u64;
        if matches!(self.kind, Kind::Move | Kind::Store) {
            let value = if self.kind == Kind::Move {
                value
            } else {
                ACCUMULATOR
            };
            for index in 0..iterations {
                let offset = destination.wrapping_add_signed(step * index as i64) as usize;
                memory[offset..offset + self.width]
                    .copy_from_slice(&value.to_le_bytes()[..self.width]);
            }
        }
        if iterations != 0 {
            if self.kind.source() {
                expected.gpr[6] = source.wrapping_add_signed(step * iterations as i64);
            }
            if self.kind != Kind::Load {
                expected.gpr[7] = destination.wrapping_add_signed(step * iterations as i64);
            }
            if self.repeat {
                expected.gpr[1] = 0;
            }
            if self.kind == Kind::Load {
                let mask = u64::MAX >> (64 - self.width * 8);
                expected.gpr[0] = if self.width < 4 {
                    (ACCUMULATOR & !mask) | (value & mask)
                } else {
                    value & mask
                };
            }
            if self.kind.comparison() {
                expected.flags = (expected.flags & !0x8d5) | 0x44;
            }
        }
        expected.pc = PC + self.bytes().len() as u64;
        expected.exit = ExitKind::Fallthrough.encode(0);
        expected
    }

    fn prepare(self, fixture: &mut Fixture, count: usize) -> (Frame, Vec<u8>) {
        let mut state = fixture.state(PC, 0x10000);
        let value = if self.segment == Tls::Fs { DATA } else { !DATA };
        state.gpr[0] = if self.kind == Kind::Scan {
            value
        } else {
            ACCUMULATOR
        };
        let high = if self.address32 {
            0x1234_5678_0000_0000
        } else {
            0
        };
        let displacement = if self.backward {
            (2 * self.width) as u64
        } else {
            0
        };
        state.gpr[1] = high | count as u64;
        state.gpr[6] = high | (SRC + displacement);
        state.gpr[7] = high | (DST + displacement);
        state.flags = (0xed7 & !0x400) | if self.backward { 0x400 } else { 0 };
        state.tls[Tls::Fs as usize] = 0x3000;
        state.tls[Tls::Gs as usize] = 0x5000;
        let mut memory = vec![0xa5; 128 * 1024];
        for index in 0..3 {
            let offset = index * self.width;
            for (base, source) in [(SRC, 0x44u64), (SRC + 0x3000, DATA), (SRC + 0x5000, !DATA)] {
                let offset = base as usize + offset;
                memory[offset..offset + self.width]
                    .copy_from_slice(&source.to_le_bytes()[..self.width]);
            }
            let destination = DST as usize + offset;
            if self.kind.comparison() {
                memory[destination..destination + self.width]
                    .copy_from_slice(&value.to_le_bytes()[..self.width]);
            }
        }
        fixture.write_bytes(0, &memory);
        (state, memory)
    }
}

#[test]
fn string_segments_cover_width_direction_repeat_and_address_size() {
    let mut fixture = Fixture::new(128 * 1024);
    for kind in [
        Kind::Move,
        Kind::Load,
        Kind::Compare,
        Kind::Store,
        Kind::Scan,
    ] {
        for width in [1, 2, 4, 8] {
            for repeat in [false, true] {
                for address32 in [false, true] {
                    for backward in [false, true] {
                        for segment in [Tls::Fs, Tls::Gs] {
                            let case = Case {
                                kind,
                                width,
                                repeat,
                                address32,
                                backward,
                                segment,
                            };
                            for count in [0, 3] {
                                case.verify(&mut fixture, count);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn address_override_truncates_the_index_before_adding_the_full_segment_base() {
    let high = 1usize << 32;
    let mut memory = Reservation::new(high + 65536).unwrap();
    let page = memory.page_size();
    for offset in [0, high] {
        memory
            .protect(offset, page, libc::PROT_READ | libc::PROT_WRITE)
            .unwrap();
    }
    // SAFETY: 仅这两个独占页可读写；数据槽按 u64 对齐，不存在 Rust 引用别名。
    unsafe {
        ((memory.base() + 0x100) as *mut u64).write(!DATA);
        ((memory.base() + high as u64 + 0x100) as *mut u64).write(DATA);
    }
    let mut arena = Arena::new(65536).unwrap();
    let mut execution = ExecutionThread::new().unwrap();
    for (prefix, segment) in [(0x64, Tls::Fs), (0x65, Tls::Gs)] {
        let bytes = [prefix, 0x67, 0x48, 0xad];
        let code = arena
            .publish(&Fixture::artifact(PC, &bytes, target()))
            .unwrap();
        let mut actual = frame(Isa::X64);
        actual.pc = PC;
        actual.gpr[0] = ACCUMULATOR;
        actual.gpr[6] = 0xabcd_0123_0000_0100;
        actual.tls[segment as usize] = high as u64;
        actual.flags = 0x202;
        let mut expected = actual.clone();
        expected.window_base = memory.base();
        expected.pc = PC + bytes.len() as u64;
        expected.exit = ExitKind::Fallthrough.encode(0);
        expected.gpr[0] = DATA;
        expected.gpr[6] = 0x108;
        // SAFETY: 逻辑窗口完整保留，唯一的 guest load 指向上面映射的高位页。
        assert_eq!(
            unsafe { execution.run(&code, &mut actual, memory.base()) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected, "{segment:?}");
    }
}

#[test]
fn every_segmented_word_preserves_the_original_offset_and_commit_side() {
    let mut fixture = Fixture::new(128 * 1024);
    for kind in [Kind::Move, Kind::Load, Kind::Compare] {
        for segment in [Tls::Fs, Tls::Gs] {
            for width in [2, 8] {
                let case = Case {
                    kind,
                    segment,
                    width,
                    repeat: false,
                    address32: true,
                    backward: false,
                };
                let artifact = Fixture::artifact(PC, &case.bytes(), target());
                let label = format!("{kind:?}-{segment:?}-{width}");
                let captured = fixture.every_word_matches_boundary(
                    &artifact,
                    BoundaryOptions::exact(&label).verify_completion(),
                    |fixture| {
                        let (before, memory) = case.prepare(fixture, 3);
                        let mut after_memory = memory.clone();
                        let after = case.expected(&before, 3, &mut after_memory);
                        BoundarySnapshot::memory(before, after, memory, after_memory)
                    },
                );
                eprintln!(
                    "{label} BRK captured={captured} unreachable={}",
                    artifact.code().len() / 4 - captured
                );
            }
        }
    }
}
