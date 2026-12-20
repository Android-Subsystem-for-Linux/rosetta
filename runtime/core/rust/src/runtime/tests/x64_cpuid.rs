use super::*;

fn run_cpuid(leaf: u64, subleaf: u64) -> ([u64; 4], Frame) {
    let code = executable(Isa::X64, &[0x0f, 0xa2]);
    let mut thread = ExecutionThread::new().unwrap();
    let mut state = frame(Isa::X64);
    state.gpr[0] = leaf;
    state.gpr[1] = subleaf;
    let before = state.clone();
    assert_eq!(
        unsafe { thread.run(&code, &mut state, 0) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(state.flags, before.flags);
    assert_eq!(state.q, before.q);
    assert_eq!(state.tls, before.tls);
    assert_eq!(state.gpr[4], before.gpr[4]);
    assert_eq!(state.pc, 0x1002);
    for register in [0, 1, 2, 3] {
        assert_eq!(state.gpr[register] >> 32, 0);
    }
    (
        [state.gpr[0], state.gpr[3], state.gpr[1], state.gpr[2]],
        state,
    )
}

#[test]
fn cpuid_reports_vendor_and_basic_features_without_avx_or_xsave() {
    let (values, _) = run_cpuid(0, 0);
    assert_eq!(values, [1, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]);
    let (values, _) = run_cpuid(1, 0);
    assert_ne!(values[3] & (1 << 26), 0, "SSE2 baseline");
    assert_eq!(values[2] & (1 << 28), 0, "AVX is not advertised");
    assert_eq!(values[2] & (1 << 26), 0, "XSAVE is not advertised");
}

#[test]
fn cpuid_extended_leaves_and_unknown_leaves_have_explicit_results() {
    assert_eq!(run_cpuid(0x8000_0000, 0).0[0], 0x8000_0008);
    assert_eq!(run_cpuid(0x8000_0001, 0).0[3] & (1 << 27), 0);
    assert_ne!(run_cpuid(0x8000_0007, 0).0[3] & (1 << 8), 0);
    assert_eq!(run_cpuid(0x8000_0008, 0).0[0], 48 | (48 << 8));
    assert_eq!(run_cpuid(0x0d, 0).0, [0; 4]);
    assert_eq!(run_cpuid(0x1234_5678, 0).0, [0; 4]);
}
