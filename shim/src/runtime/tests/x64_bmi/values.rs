use super::*;

const SLOT: usize = 0x7000;

fn assign(before: &mut Frame, kind: BmiKind, first: u64, source: u64, memory: bool) {
    match (kind, memory) {
        (BmiKind::Andn, true) => {
            before.gpr[1] = first;
            before.gpr[3] = SLOT as u64;
        }
        (BmiKind::Andn, false) => {
            before.gpr[1] = first;
            before.gpr[3] = source;
        }
        (_, true) => before.gpr[1] = SLOT as u64,
        (_, false) => before.gpr[1] = source,
    }
}

#[test]
fn register_forms_cover_all_results_and_carry_rules() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        BmiKind::Andn,
        BmiKind::Blsi,
        BmiKind::BlsMask,
        BmiKind::BlsReset,
    ] {
        for width in [4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for first in [0, 0xaaaa_5555, u64::MAX] {
                for source in VALUES {
                    let (result, flags) = bmi(kind, width, first, *source, 0xed7);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    assign(&mut before, kind, first, *source, false);
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} first={first:#x} source={source:#x}"
                    );
                    assert!(
                        state == after,
                        "{kind:?} width={width} first={first:#x} source={source:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_sources_supply_the_actual_second_operand() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x7000;
    for kind in [
        BmiKind::Andn,
        BmiKind::Blsi,
        BmiKind::BlsMask,
        BmiKind::BlsReset,
    ] {
        for width in [4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let first = if kind == BmiKind::Andn {
                    0xaaaa_5555
                } else {
                    0
                };
                let (result, flags) = bmi(kind, width, first, *source, 0xed7);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                assign(&mut before, kind, first, *source, true);
                before.flags = 0xed7;
                let mut after = before.clone();
                write_width(&mut after, 0, result, width);
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} first={first:#x} source={source:#x}"
                );
                assert!(
                    state == after,
                    "{kind:?} width={width} first={first:#x} source={source:#x}"
                );
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn every_condition_uses_the_bmi_specific_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [
        BmiKind::Andn,
        BmiKind::Blsi,
        BmiKind::BlsMask,
        BmiKind::BlsReset,
    ] {
        for width in [4, 8] {
            for condition_code in 0..16 {
                let mut bytes = encoding(kind, width, false);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for first in [0, 0xaaaa_5555, u64::MAX] {
                    for source in VALUES {
                        let (result, flags) = bmi(kind, width, first, *source, 0xed7);
                        let mut before = fixture.state(PC, STACK);
                        before.gpr[0] = DATA;
                        assign(&mut before, kind, first, *source, false);
                        before.gpr[2] = DATA;
                        before.flags = 0xed7;
                        let mut after = before.clone();
                        write_width(&mut after, 0, result, width);
                        write_width(
                            &mut after,
                            2,
                            u64::from(condition(flags, condition_code)),
                            1,
                        );
                        after.flags = flags;
                        after.deferred = [0; 4];
                        after = finish(after, bytes.len());
                        let mut state = before;
                        assert_eq!(
                            fixture.execute(&code, &mut state),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "{kind:?} width={width} first={first:#x} source={source:#x} condition={condition_code}"
                        );
                        assert!(
                            state == after,
                            "{kind:?} width={width} first={first:#x} source={source:#x}"
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("x64 BMI conditions: {count} full Frame cases");
}
