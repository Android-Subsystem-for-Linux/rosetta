//! MOVNT 的对齐存储、实际提交宽度与故障恢复。
use super::*;

fn cases(opcode: u8, floating: bool) -> Vec<(Vec<u8>, bool)> {
    let (legacy, narrow, wide) = if floating {
        (None, 0xf8, 0xfc)
    } else {
        (Some(0x66), 0xf9, 0xfd)
    };
    let mut result = Vec::new();
    if let Some(prefix) = legacy {
        result.push((vec![prefix, 0x0f, opcode, 0x1b], false));
    } else {
        result.push((vec![0x0f, opcode, 0x1b], false));
    }
    result.push((vec![0xc5, narrow, opcode, 0x1b], false));
    result.push((vec![0xc5, wide, opcode, 0x1b], true));
    result
}

fn every_movnt_brk(
    fixture: &mut Fixture,
    bytes: &[u8],
    before: &Frame,
    expected: &Frame,
    original: &[u8; 32],
    lower: &[u8; 32],
    after: &[u8; 32],
) {
    let artifact = Fixture::artifact(PC, bytes, target());
    for offset in (0..artifact.code().len()).step_by(4) {
        fixture.write_bytes(0x2000, original);
        let trapped = artifact.with_trap(offset);
        capture(&trapped);
        let code = fixture.publish(trapped);
        let mut actual = before.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                if actual == *expected {
                    assert_eq!(&fixture.bytes()[0x2000..0x2020], after, "offset={offset}");
                } else {
                    assert_eq!(&actual, before, "offset={offset}");
                    let memory = &fixture.bytes()[0x2000..0x2020];
                    assert!(
                        memory == original || memory == lower || memory == after,
                        "unexpected store stage at {offset}: {memory:02x?}"
                    );
                }
            }
            Stop::Boundary(ExitKind::Fallthrough) => {
                assert_eq!(&actual, expected, "offset={offset}");
                assert_eq!(&fixture.bytes()[0x2000..0x2020], after, "offset={offset}");
            }
            other => panic!("offset={offset}: {other:?}"),
        }
    }
}

#[test]
fn non_temporal_stores_commit_the_encoded_width() {
    let source: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x30));
    let original = [0xa5; 32];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[3].copy_from_slice(&source[..16]);
    before.q[19].copy_from_slice(&source[16..]);
    for (opcode, floating) in [(0x2b, true), (0x2b, false), (0xe7, false)] {
        for (bytes, wide) in cases(opcode, floating) {
            fixture.write_bytes(0x2000, &original);
            let expected = finish(&before, bytes.len());
            execute(&mut fixture, &before, &bytes, &expected);
            let bytes_written = if wide { 32 } else { 16 };
            let mut memory = original;
            memory[..bytes_written].copy_from_slice(&source[..bytes_written]);
            assert_eq!(
                &fixture.bytes()[0x2000..0x2020],
                &memory,
                "bytes={bytes:02x?}"
            );
        }
    }
}

#[test]
fn every_non_temporal_store_brk_has_exact_memory_commit() {
    let source: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x30));
    let original = [0xa5; 32];
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    before.q[3].copy_from_slice(&source[..16]);
    before.q[19].copy_from_slice(&source[16..]);
    for (opcode, floating) in [(0x2b, true), (0x2b, false), (0xe7, false)] {
        for (bytes, wide) in cases(opcode, floating) {
            let expected = finish(&before, bytes.len());
            let bytes_written = if wide { 32 } else { 16 };
            let mut after = original;
            after[..bytes_written].copy_from_slice(&source[..bytes_written]);
            let mut lower = original;
            if wide {
                lower[..16].copy_from_slice(&source[..16]);
            }
            every_movnt_brk(
                &mut fixture,
                &bytes,
                &before,
                &expected,
                &original,
                &lower,
                &after,
            );
        }
    }

    let bytes = [0xc5, 0xfc, 0x2b, 0x1b];
    let code = fixture.code(PC, &bytes);
    before.gpr[3] = 0x2001;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unaligned MOVNT store did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    actual.exit = before.exit;
    assert_eq!(actual, before);
}

#[test]
fn non_temporal_loads_commit_destination_and_require_aligned_memory() {
    let data: [u8; 32] = core::array::from_fn(|index| (index as u8).wrapping_add(0x40));
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(0x2000, &data);
    let mut before = state(&fixture);
    before.gpr[3] = 0x2000;
    for (bytes, vex, wide) in [
        (vec![0x66, 0x0f, 0x38, 0x2a, 0x13], false, false),
        (vec![0xc4, 0xe2, 0xf9, 0x2a, 0x13], true, false),
        (vec![0xc4, 0xe2, 0xfd, 0x2a, 0x13], true, true),
    ] {
        let mut expected = finish(&before, bytes.len());
        expected.q[2].copy_from_slice(&data[..16]);
        if vex {
            expected.q[18] = if wide {
                data[16..].try_into().unwrap()
            } else {
                [0; 16]
            };
        }
        execute(&mut fixture, &before, &bytes, &expected);
        every_brk_recovers_original_or_complete(
            &mut fixture,
            "movntdqa",
            &bytes,
            &before,
            &expected,
            Some((0x2000, &data, &data)),
        );
    }

    let bytes = [0xc4, 0xe2, 0xfd, 0x2a, 0x13];
    let code = fixture.code(PC, &bytes);
    before.gpr[3] = 0x2001;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("unaligned MOVNTDQA load did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    actual.exit = before.exit;
    assert_eq!(actual, before);
}

#[test]
fn non_temporal_stores_reject_register_destinations() {
    for (prefix, opcode) in [(0xf8, 0x2b), (0xf9, 0x2b), (0xf9, 0xe7)] {
        let bytes = [0xc5, prefix, opcode, 0xdb];
        let source = Source::new(Isa::X64, PC, &bytes[..]).unwrap();
        assert!(Compiler::compile(source, target()).is_err());
    }
    let bytes = [0xc4, 0xe2, 0xf9, 0x2a, 0xdb];
    let source = Source::new(Isa::X64, PC, &bytes[..]).unwrap();
    assert!(Compiler::compile(source, target()).is_err());
}
