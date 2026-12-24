//! SETcc/CMOVcc 的条件、宽度、内存访问与完整现场。
mod cmov;
mod values;

use super::x64_fixture::{
    Fixture,
    boundary::{BoundaryOptions, BoundarySnapshot, TrapConfig},
    condition,
    encode::legacy,
    guard::{FaultCase, FaultPage, Guard},
    write_width,
};
use super::*;

const PC: u64 = 0x2000;
const STACK: u64 = 0x8000;
const CAPACITY: usize = 128 * 1024;
const DATA: u64 = 0x1122_3344_5566_7788;
const SOURCE: u64 = 0x8877_6655_4433_2211;
const FLAGS: &[u64] = &[0, 0x202, 0x246, 0x884, 0xa95, 0xed7];

fn finish(state: Frame, length: usize) -> Frame {
    super::x64_fixture::finish(state, PC, length)
}

fn add_byte_flags(left: u64, right: u64) -> u64 {
    let result = (left + right) & 0xff;
    let mut flags = 0x202;
    if left + right > 0xff {
        flags |= 1;
    }
    if result == 0 {
        flags |= 1 << 6;
    }
    if result & 0x80 != 0 {
        flags |= 1 << 7;
    }
    if result.count_ones() & 1 == 0 {
        flags |= 1 << 2;
    }
    if (left ^ right ^ result) & 0x10 != 0 {
        flags |= 1 << 4;
    }
    if ((!(left ^ right)) & (left ^ result) & 0x80) != 0 {
        flags |= 1 << 11;
    }
    flags
}

fn recovered(actual: &Frame, expected: &Frame, details: &str) {
    let mut expected = expected.clone();
    assert!(actual.exit == expected.exit || actual.exit == ExitKind::Fallthrough.encode(0));
    expected.exit = actual.exit;
    assert_eq!(actual, &expected, "{details}");
}

#[test]
fn cmov_memory_faults_for_both_condition_values_and_preserves_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        let bytes = legacy(false, width, &[0x0f, 0x44], 0x01);
        let code = fixture.code(PC, &bytes);
        for kind in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            for condition_flags in [0, 0x40] {
                fixture.assert_memory_fault_and_retry(
                    &code,
                    FaultCase::load(0x3000, width, kind, "cmov-load"),
                    |fixture| {
                        let mut before = fixture.state(PC, STACK);
                        before.flags = condition_flags;
                        before.gpr[0] = DATA;
                        before.gpr[1] = 0x3000;
                        fixture.write(0x3000, SOURCE);
                        (before, fixture.bytes())
                    },
                    |fixture, before| {
                        fixture.write(0x3000, SOURCE);
                        let mut expected = before.clone();
                        let value = if condition_flags == 0 { DATA } else { SOURCE };
                        write_width(&mut expected, 0, value, width);
                        (finish(expected, bytes.len()), fixture.bytes())
                    },
                );
            }
        }
    }
}

#[test]
fn setcc_memory_write_faults_preserve_old_memory_and_allow_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &[0x0f, 0x94, 0x01]);
    for kind in [
        FaultPage::ReadOnly,
        FaultPage::NoAccess,
        FaultPage::EndOfFile,
    ] {
        fixture.assert_memory_fault_and_retry(
            &code,
            FaultCase::write_page(0x3000, 0x3000, 1, kind, "setcc-store"),
            |fixture| {
                let mut before = fixture.state(PC, STACK);
                before.flags = 0x40;
                before.gpr[0] = DATA;
                before.gpr[1] = 0x3000;
                let mut memory = fixture.bytes();
                memory[0x3000] = 0xa5;
                fixture.write_bytes(0, &memory);
                (before, memory)
            },
            |fixture, before| {
                let mut memory = fixture.bytes();
                memory[0x3000] = 1;
                (finish(before.clone(), 3), memory)
            },
        );
    }
}

#[test]
fn every_reachable_condition_word_recovers_the_correct_commit_side() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    let forms: [&[u8]; 4] = [
        &[0x0f, 0x94, 0xc0],
        &[0x0f, 0x94, 0x01],
        &[0x0f, 0x44, 0xc2],
        &[0x0f, 0x44, 0x01],
    ];
    for (form, bytes) in forms.into_iter().enumerate() {
        let artifact = Fixture::artifact(PC, bytes, Fixture::x64_target(false));
        let label = format!("form={form}");
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::exact(&label),
            |fixture| {
                let mut before = fixture.state(PC, STACK);
                before.flags = 0x40;
                before.gpr[0] = DATA;
                before.gpr[1] = 0x4000;
                before.gpr[2] = SOURCE;
                let mut memory = fixture.bytes();
                memory[0x4000..0x4008].copy_from_slice(&SOURCE.to_le_bytes());
                if form == 1 {
                    memory[0x4000] = 1;
                }
                fixture.write_bytes(0, &memory);
                let mut expected = before.clone();
                match form {
                    0 => write_width(&mut expected, 0, 1, 1),
                    2 | 3 => write_width(&mut expected, 0, SOURCE, 4),
                    _ => {}
                }
                BoundarySnapshot::unchanged(before, finish(expected, bytes.len()), memory)
            },
        );
    }
    eprintln!("x64 condition BRK captured={captured}");
}

#[test]
fn known_flag_setcc_words_recover_before_or_after_the_byte_write() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for (form, tail) in [[0x0f, 0x94, 0xc0], [0x0f, 0x94, 0xc4], [0x0f, 0x94, 0x01]]
        .into_iter()
        .enumerate()
    {
        let bytes = [&[0x39, 0xd8][..], &tail].concat();
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        let label = format!("form={form}");
        captured += fixture.for_each_trap_word(
            &artifact,
            TrapConfig::new(&label),
            |fixture| {
                let mut before = fixture.state(PC, STACK);
                before.flags = 0x202;
                before.gpr[0] = DATA;
                before.gpr[1] = 0x4000;
                before.gpr[3] = DATA;
                let mut memory = fixture.bytes();
                memory[0x4000..0x4008].copy_from_slice(&SOURCE.to_le_bytes());
                fixture.write_bytes(0, &memory);
                let mut compared = before.clone();
                compared.pc = PC + 2;
                compared.flags = 0x246;
                let mut expected = compared.clone();
                match form {
                    0 => write_width(&mut expected, 0, 1, 1),
                    1 => expected.gpr[0] = (DATA & !0xff00) | 0x100,
                    _ => {}
                }
                let expected = finish(expected, bytes.len());
                let mut committed_memory = memory.clone();
                if form == 2 {
                    committed_memory[0x4000] = 1;
                }
                (
                    before.clone(),
                    (before, compared, expected, memory, committed_memory),
                )
            },
            |fixture, offset, state, (before, compared, expected, memory, committed_memory)| {
                let (reference, bytes) = match state.pc {
                    pc if pc == PC => (&before, &memory),
                    pc if pc == PC + 2 => (&compared, &memory),
                    _ => (&expected, &committed_memory),
                };
                recovered(
                    &state,
                    reference,
                    &format!("form={form} offset={offset} pc={:#x}", state.pc),
                );
                assert_eq!(&fixture.bytes(), bytes, "form={form} offset={offset}");
            },
            |_, _, _, _| {},
        );
    }
    eprintln!("x64 known-flag SETcc BRK captured={captured}");
}
