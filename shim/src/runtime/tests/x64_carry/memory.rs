use super::*;

const SLOT: usize = 0x6000;

#[test]
fn memory_destinations_read_and_write_the_actual_width() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for width in [1, 2, 4, 8] {
            let bytes = immediate_encoding(kind, width, true, 1);
            let code = fixture.code(PC, &bytes);
            for left in VALUES {
                for old_carry in [0, 1] {
                    fixture.write_bytes(SLOT, &left.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.flags = 0xed6 | old_carry;
                    let (result, flags) = carry(kind, width, *left, 1, before.flags);
                    let mut after = before.clone();
                    after.flags = flags;
                    after.deferred = [0; 4];
                    after = finish(after, bytes.len());
                    let mut expected_memory = fixture.bytes();
                    expected_memory[SLOT..SLOT + width]
                        .copy_from_slice(&result.to_le_bytes()[..width]);
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} left={left:#x} cf={old_carry}"
                    );
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}
