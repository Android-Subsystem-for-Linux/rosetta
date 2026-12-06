use super::*;

#[test]
fn register_forms_cover_counts_widths_and_preserved_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        ShiftXKind::Left,
        ShiftXKind::Right,
        ShiftXKind::Arithmetic,
        ShiftXKind::RotateRight,
    ] {
        for width in [4, 8] {
            for count in [0, 1, 3, 7, 31, 32, 63, 64, 255] {
                let bytes = encoding(kind, width, false, count);
                let code = fixture.code(PC, &bytes);
                for source in VALUES {
                    let result = shiftx(kind, width, *source, u64::from(count));
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = *source;
                    before.gpr[2] = count as u64;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} count={count}"
                    );
                    assert_eq!(state, after);
                }
            }
        }
    }
}

#[test]
fn memory_sources_are_read_before_the_shift_result() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x7000;
    for kind in [
        ShiftXKind::Left,
        ShiftXKind::Right,
        ShiftXKind::Arithmetic,
        ShiftXKind::RotateRight,
    ] {
        for width in [4, 8] {
            for count in [0, 1, 31, 63, 255] {
                let bytes = encoding(kind, width, true, count);
                let code = fixture.code(PC, &bytes);
                for source in VALUES {
                    fixture.write_bytes(SLOT, &source.to_le_bytes()[..width]);
                    let result = shiftx(kind, width, *source, u64::from(count));
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = SLOT as u64;
                    before.gpr[2] = count as u64;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} count={count}"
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
}
