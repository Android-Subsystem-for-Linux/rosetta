use super::*;
use crate::ir::BitTestKind;
use bit_test::{OLD, encoding, expected, immediate_encoding};

#[test]
fn read_forms_preserve_register_and_memory_destinations() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        for memory in [false, true] {
            let bytes = encoding(BitTestKind::Test, width, memory, false);
            let code = fixture.code(PC, &bytes);
            for slot in [0x6101usize, 0x7000 - width + 1] {
                for offset in [0, 1, 15, 31, 63, -1, -15, -31] {
                    let (address, bit) = bit_test::memory_location(slot, offset, width);
                    fixture.write_bytes(address, &OLD.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = offset as u64;
                    before.gpr[3] = if memory { slot as u64 } else { OLD };
                    before.deferred = DEFERRED_SUB;
                    let (after, _) =
                        expected(&before, BitTestKind::Test, OLD, bit, width, bytes.len());
                    let expected_memory = fixture.bytes();
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "width={width} memory={memory} slot={slot:#x} offset={offset}"
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}

#[test]
fn immediate_read_forms_ignore_high_offset_bits() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        for memory in [false, true] {
            let bytes = immediate_encoding(BitTestKind::Test, width, memory, false);
            let code = fixture.code(PC, &bytes);
            fixture.write_bytes(SLOT as usize + 1, &OLD.to_le_bytes()[..width]);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = if memory { SLOT + 1 } else { OLD };
            before.deferred = DEFERRED_SUB;
            let (after, _) = expected(&before, BitTestKind::Test, OLD, 0xff, width, bytes.len());
            let expected_memory = fixture.bytes();
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
            assert_eq!(fixture.bytes(), expected_memory);
        }
    }
}

#[test]
fn every_condition_observes_only_the_tested_cf() {
    let mut fixture = Fixture::new(CAPACITY);
    for condition_code in 0..16 {
        let mut bytes = encoding(BitTestKind::Test, 4, false, false);
        bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
        let code = fixture.code(PC, &bytes);
        for old in [0, 1] {
            for original_deferred in [false, true] {
                let mut before = fixture.state(PC, STACK);
                before.gpr[2] = 0;
                before.gpr[3] = old;
                before.flags = 0x242;
                before.deferred = if original_deferred {
                    DEFERRED_SUB
                } else {
                    [0; 4]
                };
                let (mut after, _) = expected(&before, BitTestKind::Test, old, 0, 4, bytes.len());
                let predicate = u64::from(condition(after.flags, condition_code));
                write_width(&mut after, 2, predicate, 1);
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(state, after, "condition={condition_code} old={old}");
            }
        }
    }
}

#[test]
fn every_reachable_read_word_preserves_one_complete_cf_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut captured = 0;
    for memory in [false, true] {
        let bytes = encoding(BitTestKind::Test, 4, memory, false);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        let label = format!("memory={memory}");
        captured += fixture.every_word_matches_boundary(
            &artifact,
            BoundaryOptions::architectural(&label),
            |fixture| {
                fixture.write(SLOT, OLD);
                let mut before = fixture.state(PC, STACK);
                before.gpr[2] = 3;
                before.gpr[3] = if memory { SLOT } else { OLD };
                before.deferred = DEFERRED_SUB;
                let (after, _) = expected(&before, BitTestKind::Test, OLD, 3, 4, bytes.len());
                BoundarySnapshot::unchanged(before, after, fixture.bytes())
            },
        );
    }
    eprintln!("x64 BT BRK captured={captured}");
}

#[test]
fn noaccess_and_eof_load_faults_allow_a_fresh_retry() {
    let mut fixture = Fixture::new(CAPACITY);
    let slot = SLOT as usize;
    for width in [2, 4, 8] {
        let bytes = encoding(BitTestKind::Test, width, true, false);
        let code = fixture.code(PC, &bytes);
        for page in [FaultPage::NoAccess, FaultPage::EndOfFile] {
            fixture.assert_memory_fault_and_retry(
                &code,
                FaultCase::load(slot, width, page, "bt-load"),
                |fixture| {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[2] = 0;
                    before.gpr[3] = SLOT;
                    before.deferred = DEFERRED_SUB;
                    let mut memory = fixture.bytes();
                    write_slot(&mut memory, slot, OLD, width);
                    fixture.write_bytes(0, &memory);
                    (before, memory)
                },
                |fixture, before| {
                    let retry = OLD ^ 0xffff;
                    let mut memory = fixture.bytes();
                    write_slot(&mut memory, slot, retry, width);
                    fixture.write_bytes(0, &memory);
                    let (after, _) =
                        expected(before, BitTestKind::Test, retry, 0, width, bytes.len());
                    (after, memory)
                },
            );
        }
    }
}

#[test]
fn readonly_and_cross_page_reads_complete_without_a_write_probe() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        let bytes = encoding(BitTestKind::Test, width, true, false);
        let code = fixture.code(PC, &bytes);
        let page_size = fixture.memory.page_size();
        let base = (SLOT as usize).next_multiple_of(page_size);
        let next = base + page_size;
        for slot in [base, next - width + 1] {
            for protected in [base, next] {
                let guard = Guard::new(&mut fixture.memory, protected, FaultPage::ReadOnly);
                let mut before = fixture.state(PC, STACK);
                before.gpr[2] = 0;
                before.gpr[3] = slot as u64;
                before.deferred = DEFERRED_SUB;
                let mut memory = fixture.bytes();
                write_slot(&mut memory, slot, OLD, width);
                fixture.write_bytes(0, &memory);
                guard.arm(&mut fixture.memory);
                let (after, _) = expected(&before, BitTestKind::Test, OLD, 0, width, bytes.len());
                let mut state = before;
                let stop = fixture.execute(&code, &mut state);
                guard.restore(&mut fixture.memory, &mut memory);
                assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                assert_eq!(state, after);
                assert_eq!(fixture.bytes(), memory);
            }
        }
    }
}

#[test]
fn address32_bit_test_wraps_signed_offset_in_32_bits_before_segment_base() {
    let mut fixture = Fixture::new(CAPACITY);
    // 67 0f a3 13: bt dword ptr [ebx], edx（32 位地址覆盖）
    let code = fixture.code(PC, &[0x67, 0x0f, 0xa3, 0x13]);
    let target_slot = SLOT as usize;
    fixture.write_bytes(target_slot, &0x0000_0008_u32.to_le_bytes());

    // ebx = (SLOT + 4) + 高 32 位脏值，edx = -32（有符号 -4 字节），结果有效地址须为 SLOT。
    let mut before = fixture.state(PC, STACK);
    before.gpr[3] = 0xdead_beef_0000_0000 | (SLOT + 4);
    before.gpr[2] = (-29i32) as u32 as u64; // floor(-29 / 32) = -1 -> -4 字节，bit = 3
    before.flags = 0x202;
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    actual.materialize_flags().unwrap();
    assert_eq!(actual.flags & 1, 1, "bit 3 at SLOT must be 1");

    // 32 位回绕：fs_base = 0x2000，ebx = 0xffff_fffc，edx = +32（+4 字节 -> 32 位回绕到 0，最终访问 fs_base+0）。
    let fs_code = fixture.code(PC, &[0x64, 0x67, 0x0f, 0xa3, 0x13]);
    fixture.write_bytes(0x2000, &0x0000_0001_u32.to_le_bytes());
    let mut before = fixture.state(PC, STACK);
    before.tls[2] = 0x2000;
    before.gpr[3] = 0xffff_fffc;
    before.gpr[2] = 32;
    before.flags = 0x202;
    let mut actual = before;
    assert_eq!(
        fixture.execute(&fs_code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    actual.materialize_flags().unwrap();
    assert_eq!(
        actual.flags & 1,
        1,
        "32-bit wrap (0xffff_fffc + 4 == 0) + fs_base(0x2000) must read bit 0 = 1"
    );
}
