use super::*;

fn prefix(width: usize) -> Vec<u8> {
    if width == 2 {
        vec![0x66]
    } else if width == 8 {
        vec![0x48]
    } else {
        Vec::new()
    }
}

fn single(kind: MultiplyKind, width: usize, memory: bool) -> Vec<u8> {
    let mut bytes = prefix(width);
    let group = if width == 1 { 0xf6 } else { 0xf7 };
    let modrm = match (kind, memory) {
        (MultiplyKind::Unsigned, false) => 0xe3,
        (MultiplyKind::Signed, false) => 0xeb,
        (MultiplyKind::Unsigned, true) => 0x21,
        (MultiplyKind::Signed, true) => 0x29,
    };
    bytes.extend([group, modrm]);
    bytes
}

fn explicit(width: usize, immediate: Option<i8>) -> Vec<u8> {
    let mut bytes = prefix(width);
    if let Some(immediate) = immediate {
        bytes.extend([0x6b, 0xc3, immediate as u8]);
    } else {
        bytes.extend([0x0f, 0xaf, 0xc3]);
    }
    bytes
}

#[test]
fn single_operand_forms_commit_full_products() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [MultiplyKind::Unsigned, MultiplyKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = single(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for left in VALUES {
                for right in VALUES {
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = *right;
                    before.gpr[2] = DATA;
                    before.gpr[3] = *left;
                    before.flags = 0xed7;
                    let product = multiply(kind, width, *left, *right, before.flags);
                    let mut after = before.clone();
                    apply_product(&mut after, &product, width);
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} right={right:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} left={left:#x} right={right:#x}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 single-operand multiplies: {count} full Frame cases");
}

#[test]
fn two_and_three_operand_forms_only_write_the_explicit_destination() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [2, 4, 8] {
        for immediate in [None, Some(-2)] {
            let bytes = explicit(width, immediate);
            let code = fixture.code(PC, &bytes);
            for left in VALUES {
                for source in VALUES {
                    let right = immediate.map_or(*source, |value| value as i64 as u64);
                    let multiplicand = if immediate.is_some() { *source } else { *left };
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = if immediate.is_some() { DATA } else { *left };
                    before.gpr[2] = DATA;
                    before.gpr[3] = *source;
                    before.flags = 0xed7;
                    let product = multiply(
                        MultiplyKind::Signed,
                        width,
                        multiplicand,
                        right,
                        before.flags,
                    );
                    let mut after = before.clone();
                    write_width(&mut after, 0, product.low, width);
                    after.flags = product.flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "width={width} immediate={immediate:?} left={left:#x} source={source:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "width={width} immediate={immediate:?} left={left:#x} source={source:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_sources_supply_fresh_products_without_becoming_destinations() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x4000;
    for kind in [MultiplyKind::Unsigned, MultiplyKind::Signed] {
        for width in [1, 2, 4, 8] {
            let bytes = single(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                let right = 0x8000_0000_0000_0001;
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = right;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = DATA;
                before.flags = 0xed7;
                let product = multiply(kind, width, *source, right, before.flags);
                let mut after = before.clone();
                apply_product(&mut after, &product, width);
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} source={source:#x}"
                );
                assert_eq!(state, after, "{kind:?} width={width} source={source:#x}");
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
    for width in [2, 4, 8] {
        for immediate in [None, Some(-2)] {
            let mut bytes = prefix(width);
            if let Some(immediate) = immediate {
                bytes.extend([0x6b, 0x01, immediate as u8]);
            } else {
                bytes.extend([0x0f, 0xaf, 0x01]);
            }
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = SLOT as u64;
                before.gpr[2] = DATA;
                before.flags = 0xed7;
                let right = immediate.map_or(*source, |value| value as i64 as u64);
                let multiplicand = if immediate.is_some() { *source } else { DATA };
                let product = multiply(
                    MultiplyKind::Signed,
                    width,
                    multiplicand,
                    right,
                    before.flags,
                );
                let mut after = before.clone();
                write_width(&mut after, 0, product.low, width);
                after.flags = product.flags;
                after.deferred = [0; 4];
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "width={width} immediate={immediate:?} source={source:#x}"
                );
                assert_eq!(state, after);
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &source.to_le_bytes()[..width]
                );
            }
        }
    }
}

#[test]
fn every_condition_consumes_the_multiply_record() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [MultiplyKind::Unsigned, MultiplyKind::Signed] {
        for width in [1, 2, 4, 8] {
            for condition in 0..16 {
                let mut bytes = single(kind, width, false);
                bytes.extend([0x0f, 0x90 | condition, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for left in VALUES {
                    let right = 0x8000_0000_0000_0001;
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = right;
                    before.gpr[2] = DATA;
                    before.gpr[3] = *left;
                    before.flags = 0xed7;
                    let product = multiply(kind, width, *left, right, before.flags);
                    let mut after = before.clone();
                    apply_product(&mut after, &product, width);
                    let condition_value = u64::from(evaluate_condition(product.flags, condition));
                    write_width(&mut after, 2, condition_value, 1);
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} condition={condition}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} left={left:#x} condition={condition}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 multiply conditions: {count} full Frame cases");
}

fn evaluate_condition(flags: u64, condition: u8) -> bool {
    let bit = |index| flags & (1u64 << index) != 0u64;
    match condition {
        0 => bit(11),
        1 => !bit(11),
        2 => bit(0),
        3 => !bit(0),
        4 => bit(6),
        5 => !bit(6),
        6 => bit(0) || bit(6),
        7 => !bit(0) && !bit(6),
        8 => bit(7),
        9 => !bit(7),
        10 => bit(2),
        11 => !bit(2),
        12 => bit(7) != bit(11),
        13 => bit(7) == bit(11),
        14 => bit(6) || bit(7) != bit(11),
        15 => !bit(6) && bit(7) == bit(11),
        _ => unreachable!(),
    }
}
