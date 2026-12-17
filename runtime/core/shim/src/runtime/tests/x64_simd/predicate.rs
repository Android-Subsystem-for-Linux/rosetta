//! CMPSS/CMPSD 的独立真值表、NaN invalid 和 low-lane 提交。
use super::*;
use crate::ir::Width;

const SIGNALING: [bool; 8] = [false, true, true, false, false, true, true, false];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    Less,
    Equal,
    Greater,
    Unordered,
}

impl Relation {
    fn predicate(self, control: usize) -> bool {
        match control {
            0 => self == Self::Equal,
            1 => self == Self::Less,
            2 => matches!(self, Self::Less | Self::Equal),
            3 => self == Self::Unordered,
            4 => self != Self::Equal,
            5 => self != Self::Less,
            6 => !matches!(self, Self::Less | Self::Equal),
            7 => self != Self::Unordered,
            _ => unreachable!("legacy scalar predicate"),
        }
    }
}

struct Pair {
    name: &'static str,
    left: u64,
    right: u64,
    relation: Relation,
    nan: Option<bool>,
}

impl Pair {
    fn expected(
        &self,
        before: &Frame,
        length: usize,
        control: usize,
        width: Width,
        precise: bool,
    ) -> Frame {
        let mut after = finish(before, length);
        let value = if self.relation.predicate(control) {
            width.mask()
        } else {
            0
        };
        let bytes = usize::from(width.bits() / 8);
        after.q[3][..bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        if precise
            && self
                .nan
                .is_some_and(|signaling| signaling || SIGNALING[control])
        {
            after.mxcsr |= 1;
        }
        after
    }
}

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

fn pairs(double: bool) -> [Pair; 6] {
    let (one, two, qnan, snan) = if double {
        (
            0x3ff0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x7ff8_1234_5678_9abc,
            0x7ff0_1234_5678_9abc,
        )
    } else {
        (0x3f80_0000, 0x4000_0000, 0x7fc1_2345, 0x7f81_2345)
    };
    [
        Pair {
            name: "less",
            left: one,
            right: two,
            relation: Relation::Less,
            nan: None,
        },
        Pair {
            name: "equal",
            left: one,
            right: one,
            relation: Relation::Equal,
            nan: None,
        },
        Pair {
            name: "greater",
            left: two,
            right: one,
            relation: Relation::Greater,
            nan: None,
        },
        Pair {
            name: "qnan",
            left: qnan,
            right: one,
            relation: Relation::Unordered,
            nan: Some(false),
        },
        Pair {
            name: "left-snan",
            left: snan,
            right: one,
            relation: Relation::Unordered,
            nan: Some(true),
        },
        Pair {
            name: "right-snan",
            left: one,
            right: snan,
            relation: Relation::Unordered,
            nan: Some(true),
        },
    ]
}

fn instruction(double: bool, memory: bool, control: usize) -> Vec<u8> {
    let mut bytes = encoding(
        Some(if double { 0xf2 } else { 0xf3 }),
        0xc2,
        3,
        if memory { 3 } else { 7 },
        memory,
        false,
    );
    bytes.push(control as u8);
    bytes
}

#[test]
fn scalar_predicates_match_the_independent_truth_tables() {
    for double in [false, true] {
        let width = if double { Width::Double } else { Width::Word };
        let bytes = usize::from(width.bits() / 8);
        for memory in [false, true] {
            for control in 0..8 {
                for precise in [true, false] {
                    let mut fixture = Fixture::new(CAPACITY);
                    let code = fixture.publish(Fixture::artifact(
                        PC,
                        &instruction(double, memory, control),
                        target().with_x64_fast_nan(!precise),
                    ));
                    for case in pairs(double) {
                        fixture.write_bytes(SLOT as usize, &case.right.to_le_bytes()[..bytes]);
                        let mut before = state(&fixture);
                        before.q[3][..bytes].copy_from_slice(&case.left.to_le_bytes()[..bytes]);
                        before.q[7][..bytes].copy_from_slice(&case.right.to_le_bytes()[..bytes]);
                        let expected = case.expected(&before, 5, control, width, precise);
                        let mut actual = before;
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{} control={control} memory={memory} precise={precise}",
                            case.name
                        );
                        assert_eq!(
                            native(actual),
                            native(expected),
                            "{} control={control} precise={precise}",
                            case.name
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn unmasked_predicates_distinguish_quiet_and_signaling_nan_rules() {
    for double in [false, true] {
        let width = if double { Width::Double } else { Width::Word };
        let bytes = usize::from(width.bits() / 8);
        for case in &pairs(double)[3..] {
            for memory in [false, true] {
                for (control, quiet_signaling) in SIGNALING.iter().enumerate() {
                    let mut fixture = Fixture::new(CAPACITY);
                    let instruction = instruction(double, memory, control);
                    let code = fixture.publish(Fixture::artifact(
                        PC,
                        &instruction,
                        target().with_x64_fast_nan(false),
                    ));
                    fixture.write_bytes(SLOT as usize, &case.right.to_le_bytes()[..bytes]);
                    let mut before = state(&fixture);
                    before.q[3][..bytes].copy_from_slice(&case.left.to_le_bytes()[..bytes]);
                    before.q[7][..bytes].copy_from_slice(&case.right.to_le_bytes()[..bytes]);
                    before.mxcsr &= !0x80;
                    let invalid = case
                        .nan
                        .is_some_and(|signaling| signaling || *quiet_signaling);
                    let mut actual = before.clone();
                    let stop = fixture.execute(&code, &mut actual);
                    if !invalid {
                        assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
                        assert_eq!(actual, case.expected(&before, 5, control, width, true));
                        continue;
                    }
                    let Stop::Fault(fault) = stop else {
                        panic!("unmasked NaN did not fault")
                    };
                    assert_eq!(
                        (fault.signal(), fault.code(), fault.address()),
                        (libc::SIGFPE, linux_raw_sys::general::FPE_FLTINV as i32, PC)
                    );
                    let mut expected = before;
                    expected.exit = ExitKind::X64InvalidOperation.encode(5);
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}

#[test]
fn self_predicate_traps_use_the_captured_mask_not_the_overwritten_source() {
    let case = &pairs(false)[4];
    let mut instruction = encoding(Some(0xf3), 0xc2, 3, 3, false, false);
    instruction.push(5);
    for precise in [true, false] {
        let artifact = Fixture::artifact(PC, &instruction, target().with_x64_fast_nan(!precise));
        for offset in (0..artifact.code().len()).step_by(4) {
            let mut fixture = Fixture::new(CAPACITY);
            let mut before = state(&fixture);
            before.q[3][..4].copy_from_slice(&case.left.to_le_bytes()[..4]);
            let after = case.expected(&before, 5, 5, Width::Word, precise);
            let code = fixture.publish(artifact.with_trap(offset));
            let mut actual = before.clone();
            match fixture.execute(&code, &mut actual) {
                Stop::Fault(fault) => {
                    assert_eq!(fault.signal(), libc::SIGTRAP, "offset={offset}");
                    if actual.pc == before.pc {
                        assert_eq!(native(actual), native(before), "offset={offset}");
                    } else {
                        assert_eq!(native(actual), native(after), "offset={offset}");
                    }
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_eq!(native(actual), native(after))
                }
                other => panic!("offset={offset}: {other:?}"),
            }
        }
    }
}

#[test]
fn predicate_memory_faults_and_commit_points_are_exact() {
    let case = &pairs(false)[3];
    let instruction = instruction(false, true, 1);
    for precise in [true, false] {
        let mut fixture = Fixture::new(CAPACITY);
        let artifact = Fixture::artifact(PC, &instruction, target().with_x64_fast_nan(!precise));
        let point = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .unwrap();
        fixture.write_bytes(SLOT as usize, &case.right.to_le_bytes()[..4]);
        for (offset, after) in [(point.start, false), (point.end, true)] {
            let code = fixture.publish(artifact.with_trap(offset as usize));
            let mut before = state(&fixture);
            before.q[3][..4].copy_from_slice(&case.left.to_le_bytes()[..4]);
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("trap did not fire at {offset}")
            };
            assert_eq!(fault.signal(), libc::SIGTRAP);
            if after {
                assert_eq!(
                    native(actual),
                    native(case.expected(&before, 5, 1, Width::Word, precise))
                );
            } else {
                assert_eq!(native(actual), native(before));
            }
        }
    }

    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &instruction);
    let mut before = state(&fixture);
    before.gpr[3] = CAPACITY as u64 - 2;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("out-of-window predicate did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual, before);
}
