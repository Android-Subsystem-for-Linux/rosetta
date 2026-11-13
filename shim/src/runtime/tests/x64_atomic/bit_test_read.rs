use super::*;
use crate::ir::BitTestKind;
use bit_test::{OLD, condition, deferred, encoding, expected, immediate_encoding};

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
                    before.deferred = deferred();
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
            before.deferred = deferred();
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
                    deferred()
                } else {
                    [0; 4]
                };
                let (mut after, _) = expected(&before, BitTestKind::Test, old, 0, 4, bytes.len());
                let predicate = condition(after.flags, condition_code);
                write_width(&mut after, 2, u64::from(predicate), 1);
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
    let mut captured = 0;
    for memory in [false, true] {
        let bytes = encoding(BitTestKind::Test, 4, memory, false);
        let artifact = Fixture::artifact(PC, &bytes, Fixture::x64_target(false));
        let mut fixture = Fixture::new(CAPACITY);
        for (index, offset) in (0..artifact.code().len()).step_by(4).enumerate() {
            if index != 0 && index % 16 == 0 {
                drop(fixture);
                fixture = Fixture::new(CAPACITY);
            }
            fixture.write(SLOT, OLD);
            let mut before = fixture.state(PC, STACK);
            before.gpr[2] = 3;
            before.gpr[3] = if memory { SLOT } else { OLD };
            before.deferred = deferred();
            let (after, _) = expected(&before, BitTestKind::Test, OLD, 3, 4, bytes.len());
            let original_memory = fixture.bytes();
            let code = fixture.publish(artifact.with_trap(offset));
            let mut state = before.clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP);
                    assert_eq!(
                        architectural(state.clone()),
                        architectural(
                            (if state.pc == after.pc {
                                &after
                            } else {
                                &before
                            })
                            .clone()
                        ),
                        "memory={memory} offset={offset}"
                    );
                    assert_eq!(fixture.bytes(), original_memory);
                    captured += 1;
                }
                Stop::Boundary(ExitKind::Fallthrough) => {}
                other => panic!("unexpected BT stop: {other:?}"),
            }
        }
    }
    assert!(captured > 0);
    eprintln!("x64 BT BRK captured={captured}");
}
