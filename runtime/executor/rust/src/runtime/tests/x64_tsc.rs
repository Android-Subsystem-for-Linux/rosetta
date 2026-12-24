use super::*;

#[test]
fn rdtsc_uses_the_shared_counter_and_only_writes_eax_edx() {
    let code = executable(Isa::X64, &[0x0f, 0x31]);
    let mut thread = ExecutionThread::new().unwrap();
    let mut state = frame(Isa::X64);
    state.gpr[0] = u64::MAX;
    state.gpr[2] = u64::MAX;
    let before = state.clone();
    assert_eq!(
        unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let timestamp = state.gpr[0] | (state.gpr[2] << 32);
    assert!(timestamp > 0);
    assert_eq!(state.gpr[0] >> 32, 0);
    assert_eq!(state.gpr[2] >> 32, 0);
    assert_eq!(state.pc, 0x1002);
    assert_eq!(state.flags, before.flags);
    assert_eq!(state.gpr[1], before.gpr[1]);
    assert_eq!(state.gpr[3..], before.gpr[3..]);
    assert_eq!(state.q, before.q);
    assert_eq!(state.tls, before.tls);
    assert_eq!((state.fpcr, state.fpsr), (before.fpcr, before.fpsr));
}
