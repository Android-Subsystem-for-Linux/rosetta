use super::*;

#[test]
fn register_forms_commit_full_products_without_changing_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for width in [4, 8] {
        let bytes = encoding(width, false);
        let code = fixture.code(PC, &bytes);
        for left in VALUES {
            for right in VALUES {
                let (high, low) = product(width, *left, *right);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[2] = *left;
                before.gpr[3] = *right;
                before.flags = 0xed7;
                let mut after = before.clone();
                write_width(&mut after, 2, high, width);
                write_width(&mut after, 0, low, width);
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "width={width} left={left:#x} right={right:#x}"
                );
                assert_eq!(state, after);
            }
        }
    }
}

#[test]
fn memory_sources_are_read_before_either_destination_write() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x7000;
    for width in [4, 8] {
        let bytes = encoding(width, true);
        let code = fixture.code(PC, &bytes);
        for left in VALUES {
            for right in VALUES {
                fixture.write_bytes(SLOT, &right.to_le_bytes()[..width]);
                let (high, low) = product(width, *left, *right);
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[2] = *left;
                before.gpr[3] = SLOT as u64;
                before.flags = 0xed7;
                let mut after = before.clone();
                write_width(&mut after, 2, high, width);
                write_width(&mut after, 0, low, width);
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "width={width} left={left:#x} right={right:#x}"
                );
                assert_eq!(state, after);
                assert_eq!(
                    &fixture.bytes()[SLOT..SLOT + width],
                    &right.to_le_bytes()[..width]
                );
            }
        }
    }
}
