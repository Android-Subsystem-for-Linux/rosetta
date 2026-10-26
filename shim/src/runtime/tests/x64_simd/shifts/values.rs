use super::*;
use crate::runtime::tests::{x64_flags::cases::CONDITIONS, x64_integer::Alu};

#[test]
fn all_immediates_follow_bitwise_reference_including_zero_and_oversized_counts() {
    let mut fixture = Fixture::new(CAPACITY);
    let memory = fixture.bytes();
    for kind in Kind::all() {
        for destination in [0, 8, 15] {
            for count in 0..=255 {
                let case = Case {
                    kind,
                    destination,
                    count: Count::Immediate(count),
                };
                let code = fixture.code(PC, &case.bytes());
                let before = case.input(&mut fixture, u64::from(count), u64::MAX);
                let expected = case.result(&before, 0);
                let mut actual = before;
                assert_eq!(
                    fixture.execute(&code, &mut actual),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(actual, expected, "{case:?}");
            }
        }
    }
    assert_eq!(fixture.bytes(), memory);
}

#[test]
fn variable_count_uses_all_low_64_bits_ignores_high_half_and_keeps_aliases_and_fpsr() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in Kind::all().into_iter().filter(|kind| !kind.bytes) {
        for destination in 0..16 {
            for count_source in [
                Count::Register(destination),
                Count::Register((destination + 5) % 16),
                Count::Memory,
            ] {
                let case = Case {
                    kind,
                    destination,
                    count: count_source,
                };
                let code = fixture.code(PC, &case.bytes());
                for count in case.counts() {
                    for high in [0, u64::MAX, 0x8000_0000_0000_0001] {
                        let before = case.input(&mut fixture, count, high);
                        let expected = case.result(&before, count);
                        let memory = fixture.bytes();
                        let mut actual = before;
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert_eq!(actual, expected, "{case:?} count={count:#x} high={high:#x}");
                        assert_eq!(fixture.bytes(), memory);
                    }
                }
            }
        }
    }
}

#[test]
fn every_condition_after_a_shift_consumes_the_preceding_integer_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in Kind::all() {
        let counts = if kind.bytes {
            vec![Count::Immediate(3)]
        } else {
            vec![Count::Register(5), Count::Memory]
        };
        for count in counts {
            Case {
                kind,
                destination: 2,
                count,
            }
            .check_conditions(&mut fixture);
        }
    }
}

impl Case {
    fn check_conditions(self, fixture: &mut Fixture) {
        for condition in CONDITIONS {
            let mut bytes = vec![0x48, 0x01, 0xd0];
            bytes.extend(self.bytes());
            bytes.extend([condition.opcode, 0x10]);
            let code = fixture.code(PC, &bytes);
            for (left, right) in [(0, 0), (u64::MAX, 1), (0x7fff_ffff_ffff_ffff, 1), (3, 1)] {
                for count in [0, 3, u64::MAX] {
                    let mut before = self.input(fixture, count, u64::MAX);
                    before.gpr[0] = left;
                    before.gpr[2] = right;
                    let (value, flags) = Alu::Add.outcome(64, left, right, before.flags);
                    let mut expected = self.result(&before, count);
                    expected.gpr[0] = value;
                    expected.flags = flags;
                    let taken = (condition.predicate)(flags);
                    let kind = if taken {
                        ExitKind::Jump
                    } else {
                        ExitKind::Fallthrough
                    };
                    expected.pc = PC + bytes.len() as u64 + if taken { 16 } else { 0 };
                    expected.exit = kind.encode(if taken { 2 } else { 0 });
                    let mut actual = before;
                    assert_eq!(fixture.execute(&code, &mut actual), Stop::Boundary(kind));
                    assert_eq!(
                        actual, expected,
                        "{self:?} {} count={count:#x}",
                        condition.name
                    );
                }
            }
        }
    }
}
