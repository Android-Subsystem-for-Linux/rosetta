use super::*;

#[test]
fn overlapping_streams_keep_real_fallthrough_and_complete_state() {
    for case in Case::all() {
        let mut fixture = Fixture::new(65536);
        let code = fixture.publish(artifact(PC, case.bytes()));
        let trace = case.trace(&fixture);
        let memory = fixture.bytes();
        let mut state = trace[0].clone();
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(case.kind())
        );
        assert_eq!(&state, trace.last().unwrap(), "{case:?}");
        assert_eq!(fixture.bytes(), memory);
    }
}

#[test]
fn a_loop_entered_in_the_middle_runs_in_one_native_session() {
    let bytes = [0x83, 0xc0, 1, 0x83, 0xe9, 1, 0x75, 0xf8];
    let mut fixture = Fixture::new(65536);
    let code = fixture.publish(artifact(PC + 3, &bytes));
    for count in [1, 2, 257] {
        let mut state = fixture.state(PC + 3, 0x8000);
        state.gpr[0] = 7;
        state.gpr[1] = count;
        let mut expected = state.clone();
        expected.gpr[0] += count - 1;
        expected.gpr[1] = 0;
        expected.flags = (state.flags & !0x8d5) | 0x44;
        expected.pc = PC + 8;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state, expected);
    }
}

#[test]
fn memory_fault_after_an_earlier_target_keeps_prefix_and_retries_at_the_real_pc() {
    let bytes = [0x83, 0xc0, 1, 0x8b, 0x0b, 0xeb, 0x40, 0x06, 0xeb, 0xf6];
    let mut fixture = Fixture::new(65536);
    let code = fixture.publish(artifact(PC + 8, &bytes));
    let mut state = fixture.state(PC + 8, 0x8000);
    state.gpr[0] = 3;
    state.gpr[3] = 0x4000;
    fixture.write(0x4000, 17);
    let mut expected = state.clone();
    expected.gpr[0] = 4;
    expected.flags &= !0x8d5;
    expected.pc = PC + 3;
    let page = fixture.memory.page_size();
    fixture
        .memory
        .protect(0x4000, page, libc::PROT_NONE)
        .unwrap();
    let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
        panic!("real read fault");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(fault.address(), 0x4000);
    assert_eq!(state, expected);
    fixture
        .memory
        .protect(0x4000, page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    let resume = fixture.publish(artifact(state.pc, &bytes));
    expected.gpr[1] = 17;
    expected.pc = PC + 7 + 0x40;
    expected.exit = ExitKind::Jump.encode(2);
    assert_eq!(
        fixture.execute(&resume, &mut state),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(state, expected);
}
