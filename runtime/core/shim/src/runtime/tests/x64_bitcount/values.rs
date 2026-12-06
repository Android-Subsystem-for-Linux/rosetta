use super::*;

#[test]
fn register_sources_cover_zero_bit_positions_and_destination_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        BitCountKind::Popcount,
        BitCountKind::LeadingZero,
        BitCountKind::TrailingZero,
        BitCountKind::ScanForward,
        BitCountKind::ScanBackward,
    ] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                let (result, flags, write) = bit_count(kind, width, *source, 0xed7);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[3] = *source;
                before.flags = 0xed7;
                let mut after = before.clone();
                if write {
                    write_width(&mut after, 0, result, width);
                }
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} source={source:#x}"
                );
                assert_eq!(state, after, "{kind:?} width={width} source={source:#x}");
            }
        }
    }
}

#[test]
fn memory_sources_are_read_before_any_destination_write() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x7000;
    for kind in [
        BitCountKind::Popcount,
        BitCountKind::LeadingZero,
        BitCountKind::TrailingZero,
        BitCountKind::ScanForward,
        BitCountKind::ScanBackward,
    ] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                let (result, flags, write) = bit_count(kind, width, *source, 0xed7);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = SLOT as u64;
                before.flags = 0xed7;
                let mut after = before.clone();
                if write {
                    write_width(&mut after, 0, result, width);
                }
                after.flags = flags;
                after.deferred = [0; 4];
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "{kind:?} width={width} source={source:#x}"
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
fn every_condition_uses_the_bit_count_specific_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [
        BitCountKind::Popcount,
        BitCountKind::LeadingZero,
        BitCountKind::TrailingZero,
        BitCountKind::ScanForward,
        BitCountKind::ScanBackward,
    ] {
        for width in [2, 4, 8] {
            for condition_code in 0..16 {
                let mut bytes = encoding(kind, width, false);
                bytes.extend([0x0f, 0x90 | condition_code, 0xc2]);
                let code = fixture.code(PC, &bytes);
                for source in VALUES {
                    let (result, flags, write) = bit_count(kind, width, *source, 0xed7);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[2] = DATA;
                    before.gpr[3] = *source;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    if write {
                        write_width(&mut after, 0, result, width);
                    }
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
                        "{kind:?} width={width} source={source:#x} condition={condition_code}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} source={source:#x} condition={condition_code}"
                    );
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 bit count conditions: {count} full Frame cases");
}
