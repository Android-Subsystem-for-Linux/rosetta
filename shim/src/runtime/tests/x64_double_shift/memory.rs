use super::*;

const SLOT: usize = 0x6000;

#[test]
fn memory_destinations_cover_counts_and_real_writes() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true, None);
            let code = fixture.code(PC, &bytes);
            for left in VALUES {
                for count in [0, 1, 2, 15, 16, 17, 31, 32, 33, 63, 64, 255] {
                    fixture.write_bytes(SLOT, &left.to_le_bytes()[..width]);
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.gpr[0] = 0xdead_beef;
                    before.gpr[1] = count;
                    before.flags = 0xed7;
                    let (result, flags) =
                        double_shift(kind, width, *left, before.gpr[0], count, before.flags);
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
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} left={left:#x} count={count}"
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), expected_memory);
                }
            }
        }
    }
}

#[test]
fn zero_count_memory_reads_preserve_old_record_without_write() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [2, 4, 8] {
            let bytes = encoding(kind, width, true, None);
            let code = fixture.code(PC, &bytes);
            fixture.write_bytes(SLOT, &DATA.to_le_bytes()[..width]);
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = SLOT as u64;
            before.gpr[1] = 0;
            before.flags = 0x202;
            before.deferred = [
                0,
                1,
                u64::from(u32::MAX),
                crate::ir::Binary::Sub.flag_tag(crate::ir::Width::Word),
            ];
            let mut after = before.clone();
            after.materialize_flags().unwrap();
            after = finish(after, bytes.len());
            let original = fixture.bytes();
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after);
            assert_eq!(fixture.bytes(), original);
        }
    }
}
