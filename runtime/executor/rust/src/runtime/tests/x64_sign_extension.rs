//! 累加器符号扩展、RDX 符号填充与精确恢复。
use super::x64_fixture::{
    DEFERRED_SUB, Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot},
    finish, write_width,
};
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

const CASES: [Case; 6] = [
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
];

fn prepare(fixture: &Fixture, case: Case, value: u64) -> (Frame, Frame) {
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = value;
    before.gpr[2] = DATA;
    before.flags = 0x202;
    before.deferred = DEFERRED_SUB;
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
    let sign = 1u64 << (source_width * 8 - 1);
    let result = if case.fill {
        if value & sign != 0 { u64::MAX } else { 0 }
    } else {
        ((value & mask) ^ sign).wrapping_sub(sign)
    };
    write_width(
        &mut after,
        if case.fill { 2 } else { 0 },
        result,
        case.width,
    );
    after.materialize_flags().unwrap();
    (before, finish(after, PC, case.bytes.len()))
}

#[test]
fn all_widths_preserve_flags_and_write_only_the_architectural_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in CASES {
        let code = fixture.code(PC, case.bytes);
        for &value in VALUES {
            let (before, after) = prepare(&fixture, case, value);
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "{} value={value:#x}",
                case.name
            );
            assert_eq!(state, after, "{} value={value:#x}", case.name);
        }
    }
}

#[test]
fn every_reachable_sign_extension_word_restores_the_complete_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for case in CASES {
        let artifact = Fixture::artifact(PC, case.bytes, Fixture::x64_target(false));
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::exact(case.name),
            |fixture| {
                let (mut before, after) = prepare(fixture, case, 0xdead_beef);
                before.materialize_flags().unwrap();
                BoundarySnapshot::registers(before, after)
            },
        );
    }
    eprintln!("x64 sign extension BRK captured={captured}");
}

#[test]
fn cqo_feeds_signed_division_with_the_correct_high_dividend() {
    let mut fixture = Fixture::new(CAPACITY);
    let bytes = [0x48, 0x99, 0x48, 0xf7, 0xfb];
    let code = fixture.code(PC, &bytes);
    let mut before = fixture.state(PC, STACK);
    before.gpr[0] = (-10i64) as u64;
    before.gpr[2] = DATA;
    before.gpr[3] = 3;
    before.flags = 0xed7;
    let mut after = before.clone();
    after.gpr[0] = (-3i64) as u64;
    after.gpr[2] = (-1i64) as u64;
    after = finish(after, PC, bytes.len());
    let mut state = before;
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state, after);
}
