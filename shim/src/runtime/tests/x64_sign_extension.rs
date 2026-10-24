//! 累加器符号扩展、RDX 符号填充与精确恢复。
mod values;

use super::x64_fixture::Fixture;
use super::*;

const PC: u64 = 0x4800;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const VALUES: &[u64] = &[
    0,
    1,
    0x7f,
    0x80,
    0x7fff,
    0x8000,
    0x7fff_ffff,
    0x8000_0000,
    0x8000_0000_0000_0000,
    0xdead_beef,
    u64::MAX,
];

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    bytes: &'static [u8],
    width: usize,
    fill: bool,
}

fn cases() -> [Case; 6] {
    [
        Case {
            name: "cbw",
            bytes: &[0x66, 0x98],
            width: 2,
            fill: false,
        },
        Case {
            name: "cwde",
            bytes: &[0x98],
            width: 4,
            fill: false,
        },
        Case {
            name: "cdqe",
            bytes: &[0x48, 0x98],
            width: 8,
            fill: false,
        },
        Case {
            name: "cwd",
            bytes: &[0x66, 0x99],
            width: 2,
            fill: true,
        },
        Case {
            name: "cdq",
            bytes: &[0x99],
            width: 4,
            fill: true,
        },
        Case {
            name: "cqo",
            bytes: &[0x48, 0x99],
            width: 8,
            fill: true,
        },
    ]
}

fn write_width(state: &mut Frame, register: usize, value: u64, width: usize) {
    if width == 4 {
        state.gpr[register] = value as u32 as u64;
    } else {
        let mut bytes = state.gpr[register].to_le_bytes();
        bytes[..width].copy_from_slice(&value.to_le_bytes()[..width]);
        state.gpr[register] = u64::from_le_bytes(bytes);
    }
}

fn prepare(fixture: &Fixture, case: &Case, value: u64) -> (Frame, Frame) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = value;
    before.gpr[2] = DATA;
    before.flags = 0x202;
    before.deferred = [
        0,
        1,
        u64::from(u32::MAX),
        crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
    ];
    let mut after = before.clone();
    let source_width = if case.fill {
        case.width
    } else {
        case.width / 2
    };
    let mask = if source_width == 8 {
        u64::MAX
    } else {
        (1u64 << (source_width * 8)) - 1
    };
    let result = if case.fill {
        if value & (1u64 << (source_width * 8 - 1)) != 0 {
            u64::MAX
        } else {
            0
        }
    } else {
        let sign = 1u64 << (source_width * 8 - 1);
        ((value & mask) ^ sign).wrapping_sub(sign)
    };
    write_width(
        &mut after,
        if case.fill { 2 } else { 0 },
        result,
        case.width,
    );
    after.materialize_flags().unwrap();
    after.pc = PC + case.bytes.len() as u64;
    after.exit = ExitKind::Fallthrough.encode(0);
    (before, after)
}
