use super::*;

fn encoding(high: bool, store: bool, double: bool) -> Vec<u8> {
    let opcode = match (high, store) {
        (false, false) => 0x12,
        (false, true) => 0x13,
        (true, false) => 0x16,
        (true, true) => 0x17,
    };
    let mut bytes = Vec::with_capacity(4);
    if double {
        bytes.push(0x66);
    }
    bytes.extend([0x0f, opcode, 0x1b]);
    bytes
}

fn expected_load(before: &Frame, high: bool, bytes: [u8; 8], length: usize) -> Frame {
    let mut expected = finish(before, length);
    let start = if high { 8 } else { 0 };
    expected.q[3][start..start + 8].copy_from_slice(&bytes);
    expected
}

#[test]
fn partial_loads_only_replace_the_selected_half() {
    for double in [false, true] {
        for high in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(high, false, double);
            let code = fixture.code(PC, &bytes);
            let input = [1, 3, 5, 7, 9, 11, 13, 15];
            fixture.write_bytes(SLOT as usize, &input);
            let mut state = state(&fixture);
            let before = state.clone();
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state, expected_load(&before, high, input, bytes.len()));
        }
    }
}

#[test]
fn partial_stores_only_replace_the_selected_half() {
    for double in [false, true] {
        for high in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let bytes = encoding(high, true, double);
            let code = fixture.code(PC, &bytes);
            fixture.write_bytes(SLOT as usize, &[0xcc; 16]);
            let mut state = state(&fixture);
            let before = state.clone();
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            let mut memory = [0xcc; 16];
            let start = if high { 8 } else { 0 };
            memory[..8].copy_from_slice(&before.q[3][start..start + 8]);
            assert_eq!(&fixture.bytes()[SLOT as usize..SLOT as usize + 16], &memory);
            assert_eq!(state, finish(&before, bytes.len()));
        }
    }
}

#[test]
fn partial_load_fault_preserves_old_vector_and_precise_resume_state() {
    for double in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(true, false, double);
        let code = fixture.code(PC, &bytes);
        let mut state = state(&fixture);
        state.gpr[3] = CAPACITY as u64 - 4;
        let before = state.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
            panic!("out-of-window partial load did not fault")
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(state, before);
    }
}

#[test]
fn partial_load_trap_before_and_after_memory_commit_is_exact() {
    for double in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let bytes = encoding(true, false, double);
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
            let mut state = state(&fixture);
            let before = state.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
                panic!("trap did not fire at {offset}")
            };
            assert_eq!(fault.signal(), libc::SIGTRAP);
            if after {
                assert_eq!(state, expected_load(&before, true, input, bytes.len()));
            } else {
                assert_eq!(state, before);
            }
        }
    }
}
