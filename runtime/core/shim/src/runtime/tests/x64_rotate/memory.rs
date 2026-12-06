use super::*;

const SLOT: usize = 0x4000;

pub(super) fn encoding(kind: RotateKind, width: usize, cl: bool) -> Vec<u8> {
    super::encoding(kind, width, true, cl, false)
}

fn bytes(value: u64, width: usize) -> Vec<u8> {
    value.to_le_bytes()[..width].to_vec()
}

fn expected(mut before: Frame, flags: u64, length: usize) -> Frame {
    before.flags = flags;
    before.deferred = [0; 4];
    finish(before, length)
}

#[test]
fn memory_rotates_cover_width_counts_and_real_writes() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut count = 0;
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            let bytes_code = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes_code);
            for rotate_count in [0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 63, 64, 255] {
                for value in VALUES {
                    fixture.write_bytes(SLOT, &bytes(*value, width));
                    let mut before = fixture.state(PC, STACK);
                    before.gpr[3] = SLOT as u64;
                    before.gpr[1] = rotate_count;
                    before.flags = 0xed7;
                    let (result, flags) = rotate(kind, width, *value, rotate_count, before.flags);
                    let after = expected(before.clone(), flags, bytes_code.len());
                    let mut expected_memory = fixture.bytes();
                    expected_memory[SLOT..SLOT + width].copy_from_slice(&bytes(result, width));
                    let mut state = before;
                    assert_eq!(
                        fixture.execute(&code, &mut state),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{kind:?} width={width} value={value:#x} count={rotate_count}"
                    );
                    assert_eq!(state, after);
                    assert_eq!(fixture.bytes(), expected_memory);
                    count += 1;
                }
            }
        }
    }
    eprintln!("x64 memory rotates: {count} full Frame cases");
}

#[test]
fn zero_count_memory_reads_preserve_old_record_without_write() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [1, 2, 4, 8] {
            let mut bytes_code = encoding(kind, width, false);
            bytes_code.push(0);
            let code = fixture.code(PC, &bytes_code);
            fixture.write_bytes(SLOT, &bytes(DATA, width));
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
            after = finish(after, bytes_code.len());
            let original = fixture.bytes();
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after, "{kind:?} width={width}");
            assert_eq!(fixture.bytes(), original);
        }
    }
}

#[test]
fn effective_zero_counts_follow_plain_and_carry_rules() {
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for (width, count) in [(1, 8), (2, 16), (1, 9), (2, 17)] {
            let bytes_code = encoding(kind, width, true);
            let code = fixture.code(PC, &bytes_code);
            fixture.write_bytes(SLOT, &bytes(0x81, width));
            let mut before = fixture.state(PC, STACK);
            before.gpr[3] = SLOT as u64;
            before.gpr[1] = count;
            before.flags = 0xed7;
            let (result, flags) = rotate(kind, width, 0x81, count, before.flags);
            let after = expected(before.clone(), flags, bytes_code.len());
            let mut state = before;
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, after, "{kind:?} width={width} count={count}");
            assert_eq!(&fixture.bytes()[SLOT..SLOT + width], bytes(result, width));
        }
    }
}
