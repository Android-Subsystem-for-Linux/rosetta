use super::*;

#[test]
fn register_forms_cover_zero_full_sparse_and_alternating_masks() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [BitPermuteKind::Deposit, BitPermuteKind::Extract] {
        for width in [4, 8] {
            let bytes = encoding(kind, width, false);
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                for mask in VALUES {
                    let result = permute(kind, width, *source, *mask);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = *source;
                    before.gpr[3] = *mask;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                }
            }
        }
    }
}

#[test]
fn memory_masks_are_read_before_the_permutation() {
    let mut fixture = Fixture::new(CAPACITY);
    const SLOT: usize = 0x7000;
    for kind in [BitPermuteKind::Deposit, BitPermuteKind::Extract] {
        for width in [4, 8] {
            let bytes = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes);
            for source in VALUES {
                for mask in VALUES {
                    fixture.write_bytes(SLOT, &mask.to_le_bytes()[..width]);
                    let result = permute(kind, width, *source, *mask);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[0] = DATA;
                    before.gpr[1] = *source;
                    before.gpr[3] = SLOT as u64;
                    before.flags = 0xed7;
                    let mut after = before.clone();
                    write_width(&mut after, 0, result, width);
                    after = finish(after, bytes.len());
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                    assert_eq!(
                        state, after,
                        "{kind:?} width={width} source={source:#x} mask={mask:#x}"
                    );
                    assert_eq!(
                        &fixture.bytes()[SLOT..SLOT + width],
                        &mask.to_le_bytes()[..width]
                    );
                }
            }
        }
    }
}
