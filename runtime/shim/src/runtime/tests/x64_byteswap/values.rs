use super::*;

#[test]
fn bswap_reverses_register_bytes_and_preserves_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for (prefix, width) in [(&[][..], 4), (&[0x48][..], 8)] {
        let mut bytes = prefix.to_vec();
        bytes.extend([0x0f, 0xcb]);
        let code = fixture.code(PC, &bytes);
        for value in VALUES {
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = *value;
            before.flags = 0xed7;
            let mut after = before.clone();
            write_width(&mut after, 3, reversed_value(*value, width), width);
            after = finish(after, bytes.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough),
                "width={width} value={value:#x}"
            );
            assert_eq!(state, after, "width={width} value={value:#x}");
        }
    }
}

#[test]
fn movbe_loads_and_stores_actual_reversed_memory_bytes() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x6000;
    for width in [2, 4, 8] {
        for store in [false, true] {
            let bytes = movbe(width, store);
            let code = fixture.code(PC, &bytes);
            for value in VALUES {
                fixture.write_bytes(SLOT, &reversed(*value, width));
                let mut before = fixture.state(PC, STACK);
                before.gpr[0] = DATA;
                before.gpr[1] = SLOT as u64;
                before.flags = 0xed7;
                let mut after = before.clone();
                if !store {
                    write_width(&mut after, 0, *value, width);
                }
                after = finish(after, bytes.len());
                let mut state = before;
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough),
                    "store={store} width={width} value={value:#x}"
                );
                assert_eq!(state, after);
                let expected = if store {
                    reversed(DATA, width)
                } else {
                    reversed(*value, width)
                };
                assert_eq!(&fixture.bytes()[SLOT..SLOT + width], expected);
            }
        }
    }
}
