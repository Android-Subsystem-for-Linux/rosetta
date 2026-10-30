//! MOVSS/MOVSD 的寄存器合并、内存清零与精确提交。
use super::*;

fn encoding(prefix: u8, store: bool, memory: bool) -> Vec<u8> {
    vec![
        prefix,
        0x0f,
        if store { 0x11 } else { 0x10 },
        if memory { 0x1b } else { 0xdf },
    ]
}

fn width(prefix: u8) -> usize {
    if prefix == 0xf3 { 4 } else { 8 }
}

fn expected_load(before: &Frame, prefix: u8, input: [u8; 8]) -> Frame {
    let mut expected = finish(before, 4);
    expected.q[3] = [0; 16];
    expected.q[3][..width(prefix)].copy_from_slice(&input[..width(prefix)]);
    expected
}

#[test]
fn scalar_register_moves_merge_only_the_low_lane() {
    for prefix in [0xf3, 0xf2] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(prefix, false, false);
        let code = fixture.code(PC, &bytes);
        let mut actual = state(&fixture);
        let mut expected = actual.clone();
        expected.pc += 4;
        let source = expected.q[7];
        expected.q[3][..width(prefix)].copy_from_slice(&source[..width(prefix)]);
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn scalar_memory_loads_zero_upper_and_stores_only_the_low_lane() {
    for prefix in [0xf3, 0xf2] {
        let input = [1, 3, 5, 7, 9, 11, 13, 15];
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &input);
        let load_bytes = encoding(prefix, false, true);
        let load = fixture.code(PC, &load_bytes);
        let before = state(&fixture);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&load, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected_load(&before, prefix, input));

        let store_bytes = encoding(prefix, true, true);
        let store = fixture.code(PC, &store_bytes);
        fixture.write_bytes(SLOT as usize, &[0xcc; 16]);
        let before = state(&fixture);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&store, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let mut memory = [0xcc; 16];
        memory[..width(prefix)].copy_from_slice(&before.q[3][..width(prefix)]);
        assert_eq!(&fixture.bytes()[SLOT as usize..SLOT as usize + 16], &memory);
        assert_eq!(actual, finish(&before, 4));
    }
}

#[test]
fn scalar_load_fault_and_memory_commit_points_are_exact() {
    for prefix in [0xf3, 0xf2] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(prefix, false, true);
        let artifact = Fixture::artifact(PC, &bytes, target());
        let point = artifact
            .state_points()
            .iter()
            .find(|point| point.memory)
            .unwrap();
        let input = [2, 4, 6, 8, 10, 12, 14, 16];
        fixture.write_bytes(SLOT as usize, &input);
        for (offset, after) in [(point.start, false), (point.end, true)] {
            let code = fixture.publish(artifact.with_trap(offset as usize));
            let mut actual = state(&fixture);
            let before = actual.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("trap did not fire at {offset}")
            };
            assert_eq!(fault.signal(), libc::SIGTRAP);
            if after {
                assert_eq!(actual, expected_load(&before, prefix, input));
            } else {
                assert_eq!(actual, before);
            }
        }

        let code = fixture.code(PC, &bytes);
        let mut actual = state(&fixture);
        actual.gpr[3] = CAPACITY as u64 - 2;
        let before = actual.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("out-of-window scalar load did not fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(actual, before);
    }
}
