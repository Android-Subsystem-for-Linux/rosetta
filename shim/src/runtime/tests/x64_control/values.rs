use super::*;

#[test]
fn disabled_shadow_stack_reads_preserve_the_destination_and_full_frame() {
    let mut fixture = Fixture::new(65536);
    for bytes in [
        &[0xf3, 0x48, 0x0f, 0x1e, 0xc9][..],
        &[0xf3, 0x0f, 0x1e, 0xc9][..],
    ] {
        let code = fixture.code(PC, bytes);
        let mut actual = fixture.state(PC, STACK);
        actual.gpr[1] = MARKER;
        let mut expected = actual.clone();
        expected.pc += bytes.len() as u64;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(actual, expected);
    }
}

#[test]
fn near_calls_capture_old_operands_and_push_the_real_return_address() {
    let mut fixture = Fixture::new(65536);
    for case in CallCase::registers().into_iter().chain(CallCase::memory()) {
        let code = fixture.code(case.pc, &case.bytes);
        for flags in [0x202, 0x246, 0xa96, 0xed7] {
            let mut state = fixture.prepare(&case);
            state.flags = flags;
            let mut memory = fixture.bytes();
            let expected = Fixture::boundary(
                Fixture::called(&state, case.target),
                ExitKind::Call,
                case.bytes.len() as u8,
            );
            memory[STACK as usize - 8..STACK as usize]
                .copy_from_slice(&(case.pc + case.bytes.len() as u64).to_le_bytes());
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Call)
            );
            assert_eq!(state, expected, "{} flags={flags:#x}", case.name);
            assert_eq!(fixture.bytes(), memory, "{} flags={flags:#x}", case.name);
        }
    }
}

#[test]
fn near_returns_read_real_stack_and_zero_extend_the_unsigned_adjustment() {
    let mut fixture = Fixture::new(65536);
    for (bytes, pop_bytes) in [
        (vec![0xc3], 0),
        (vec![0xc2, 0, 0], 0),
        (vec![0xc2, 0, 0x80], 0x8000),
        (vec![0xc2, 0xff, 0xff], 0xffff),
        (vec![0xf3, 0xc3], 0),
        (vec![0xf2, 0xc3], 0),
        (vec![0xf2, 0xc2, 0xff, 0xff], 0xffff),
        (vec![0x67, 0xc2, 0xff, 0xff], 0xffff),
    ] {
        let code = fixture.code(PC, &bytes);
        for (rsp, destination) in [(STACK, 0x7fff_1234_abcd), (STACK + 3, 0x1234)] {
            fixture.write(rsp, destination);
            let mut state = fixture.state(PC, STACK);
            state.gpr[4] = rsp;
            let memory = fixture.bytes();
            let expected = Fixture::boundary(
                Fixture::returned(&state, destination, pop_bytes),
                ExitKind::Return,
                bytes.len() as u8,
            );
            assert_eq!(
                fixture.execute(&code, &mut state),
                Stop::Boundary(ExitKind::Return)
            );
            assert_eq!(state, expected, "pop={pop_bytes:#x} rsp={rsp:#x}");
            assert_eq!(fixture.bytes(), memory);
        }
    }
}

#[test]
fn guest_store_replaces_the_return_address_without_a_private_return_stack() {
    let mut fixture = Fixture::new(65536);
    fixture.write(STACK, 0x1111);
    // MOV RAX,imm64; MOV [RSP],RAX; RET.
    let destination = 0x7fff_abcd_9876u64;
    let mut bytes = vec![0x48, 0xb8];
    bytes.extend_from_slice(&destination.to_le_bytes());
    bytes.extend_from_slice(&[0x48, 0x89, 0x04, 0x24, 0xc3]);
    let code = fixture.code(PC, &bytes);
    let mut state = fixture.state(PC, STACK);
    let mut expected = Fixture::returned(&state, destination, 0);
    expected.gpr[0] = destination;
    expected = Fixture::boundary(expected, ExitKind::Return, 1);
    assert_eq!(
        fixture.execute(&code, &mut state),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(state, expected);
    assert_eq!(fixture.read(STACK), destination);
}

#[test]
fn call_and_return_preserve_deferred_arithmetic_flags() {
    let mut fixture = Fixture::new(65536);
    let call = fixture.code(PC, &[0x48, 0x01, 0xd8, 0xff, 0xd1]);
    let ret = fixture.code(0x2001, &[0xc3]);
    fixture.write(STACK - 8, MARKER);
    let mut state = fixture.state(PC, STACK);
    state.flags = 0x202;
    state.gpr[0] = u64::MAX;
    state.gpr[3] = 1;
    state.gpr[1] = 0x2001;
    let mut expected = Fixture::called(&state, 0x2001);
    expected.gpr[0] = 0;
    expected.flags = 0x257;
    expected = Fixture::boundary(expected, ExitKind::Call, 2);
    assert_eq!(
        fixture.execute(&call, &mut state),
        Stop::Boundary(ExitKind::Call)
    );
    assert_eq!(state, expected);
    let expected = Fixture::boundary(Fixture::returned(&expected, PC + 5, 0), ExitKind::Return, 1);
    assert_eq!(
        fixture.execute(&ret, &mut state),
        Stop::Boundary(ExitKind::Return)
    );
    assert_eq!(state, expected);
    assert_eq!(fixture.read(STACK - 8), PC + 5);
}

fn drive(
    fixture: &mut Fixture,
    snippets: &[Arc<Executable>],
    state: &mut Frame,
    boundaries: usize,
) {
    for boundary in 0..=boundaries {
        let code = snippets
            .iter()
            .find(|code| code.artifact().entry() == state.pc)
            .unwrap_or_else(|| panic!("unmapped test snippet pc={:#x}", state.pc));
        let stop = fixture.execute(code, state);
        if boundary == boundaries {
            assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
        } else {
            assert!(matches!(
                stop,
                Stop::Boundary(ExitKind::Call | ExitKind::Return)
            ));
        }
    }
}

#[test]
fn nested_direct_and_indirect_calls_use_only_the_guest_stack() {
    let mut fixture = Fixture::new(65536);
    let mut direct = vec![0xe8];
    direct.extend_from_slice(&(0x2001i32 - (PC as i32 + 5)).to_le_bytes());
    let snippets = [
        fixture.code(PC, &direct),
        fixture.code(PC + 5, &[0x90]),
        fixture.code(0x2001, &[0xff, 0xd1]),
        fixture.code(0x2003, &[0xc3]),
        fixture.code(0x3001, &[0xb8, 42, 0, 0, 0, 0xc3]),
    ];
    let mut state = fixture.state(PC, STACK);
    state.gpr[1] = 0x3001;
    let mut expected = state.clone();
    expected.gpr[0] = 42;
    expected.pc = PC + 6;
    drive(&mut fixture, &snippets, &mut state, 4);
    assert_eq!(state, expected);
    assert_eq!(fixture.read(STACK - 8), PC + 5);
    assert_eq!(fixture.read(STACK - 16), 0x2003);
}

#[test]
fn recursive_calls_unwind_real_stack_slots_across_cold_entries() {
    let mut fixture = Fixture::new(65536);
    let body = [
        0x48, 0x83, 0xf8, 0, // CMP RAX,0.
        0x74, 10, // JE the base RET.
        0x48, 0x83, 0xe8, 1, // SUB RAX,1.
        0xe8, 0xf1, 0xff, 0xff, 0xff, // CALL the beginning.
        0xc3, 0xc3,
    ];
    let snippets = [
        fixture.code(PC, &body),
        fixture.code(PC + 15, &[0xc3]),
        fixture.code(0x5003, &[0x90]),
    ];
    fixture.write(STACK, 0x5003);
    let mut state = fixture.state(PC, STACK);
    state.gpr[0] = 4;
    state.flags = 0x202;
    let mut expected = state.clone();
    expected.gpr[0] = 0;
    expected.gpr[4] = STACK + 8;
    expected.flags = 0x246;
    expected.pc = 0x5004;
    drive(&mut fixture, &snippets, &mut state, 9);
    assert_eq!(state, expected);
    for depth in 1..=4 {
        assert_eq!(fixture.read(STACK - depth * 8), PC + 15);
    }
}
