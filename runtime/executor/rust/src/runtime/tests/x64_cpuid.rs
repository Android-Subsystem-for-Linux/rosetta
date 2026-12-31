use super::*;
use crate::target::A64Features;

fn run_cpuid_with(target: crate::target::Target, leaf: u64, subleaf: u64) -> ([u64; 4], Frame) {
    let source = Source::new(Isa::X64, 0x1000, &[0x0f, 0xa2][..]).unwrap();
    let artifact = Compiler::compile(source, target).unwrap();
    capture(&artifact);
    let code = Arena::new(65536).unwrap().publish(&artifact).unwrap();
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
fn cpuid_advertises_x86_64_v3_and_respects_dynamic_crypto_and_avx_gating() {
    let base = target();
    // 默认 Target：AVX/AVX2/FMA/F16C/XSAVE/OSXSAVE/BMI1/BMI2/CLFLUSHOPT/SHA/RDTSCP 开启，AES/PMULL 未开启。
    assert_eq!(
        run_cpuid_with(base, 0, 0).0,
        [0x0d, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]
    );
    let leaf1 = run_cpuid_with(base, 1, 0).0;
    assert_ne!(leaf1[3] & (1 << 26), 0, "SSE2 baseline");
    let avx_bits = (1 << 12) | (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);
    assert_eq!(leaf1[2] & avx_bits, avx_bits, "FMA/XSAVE/OSXSAVE/AVX/F16C");
    assert_eq!(leaf1[2] & ((1 << 1) | (1 << 25)), 0, "AES/PCLMUL gated off");

    let leaf7 = run_cpuid_with(base, 7, 0).0;
    assert_eq!(
        leaf7,
        [
            0,
            (1 << 3) | (1 << 5) | (1 << 8) | (1 << 23) | (1 << 29),
            0,
            0
        ]
    );
    assert_eq!(run_cpuid_with(base, 7, 1).0, [0; 4]);
    assert_eq!(run_cpuid_with(base, 0x0d, 0).0, [7, 832, 832, 0]);
    assert_eq!(run_cpuid_with(base, 0x0d, 1).0, [1, 0, 0, 0]);
    assert_eq!(run_cpuid_with(base, 0x0d, 2).0, [256, 576, 0, 0]);
    assert_eq!(run_cpuid_with(base, 0x0d, 3).0, [0; 4]);

    // 开启原生 AES + PMULL：Leaf 1 ECX 补齐 AES(25) 与 PCLMULQDQ(1)。
    let crypto_feat = A64Features::new(false, false).with_crypto(true, true);
    let crypto_target = crate::target::Target::new(crypto_feat, A64Features::new(false, false))
        .unwrap()
        .with_x64_address_width(crate::target::X64AddressWidth::Bits48);
    let crypto_leaf1 = run_cpuid_with(crypto_target, 1, 0).0;
    assert_eq!(
        crypto_leaf1[2] & ((1 << 1) | (1 << 25)),
        (1 << 1) | (1 << 25)
    );

    // 仅禁用 AVX2（DISABLE_AVX2，对应 BOX64_AVX=1）：保留 AVX/XSAVE/OSXSAVE/F16C 与 Leaf 0xD，清除 FMA 与 AVX2。
    let avx1_only = base.with_x64_cpu_features(asl_abi_shim::EXECUTION_CPU_DISABLE_AVX2);
    let avx1_bits = (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);
    assert_eq!(run_cpuid_with(avx1_only, 0, 0).0[0], 0x0d);
    let avx1_leaf1 = run_cpuid_with(avx1_only, 1, 0).0;
    assert_eq!(avx1_leaf1[2] & avx1_bits, avx1_bits);
    assert_eq!(avx1_leaf1[2] & (1 << 12), 0, "FMA gated off in AVX1 mode");
    assert_eq!(
        run_cpuid_with(avx1_only, 7, 0).0[1],
        (1 << 3) | (1 << 8) | (1 << 23) | (1 << 29)
    );
    assert_eq!(run_cpuid_with(avx1_only, 0x0d, 0).0, [7, 832, 832, 0]);

    // 关闭 AVX（DISABLE_AVX）：Leaf 0 max=7，清除 AVX/FMA/XSAVE/OSXSAVE/F16C/AVX2 与 Leaf 0xD。
    let no_avx = base.with_x64_cpu_features(asl_abi_shim::EXECUTION_CPU_DISABLE_AVX);
    assert_eq!(run_cpuid_with(no_avx, 0, 0).0[0], 7);
    assert_eq!(run_cpuid_with(no_avx, 1, 0).0[2] & avx_bits, 0);
    assert_eq!(
        run_cpuid_with(no_avx, 7, 0).0[1],
        (1 << 3) | (1 << 8) | (1 << 23) | (1 << 29)
    );
    assert_eq!(run_cpuid_with(no_avx, 0x0d, 0).0, [0; 4]);
}

#[test]
fn cpuid_extended_leaves_and_unknown_leaves_have_explicit_results() {
    let base = target();
    assert_eq!(run_cpuid_with(base, 0x8000_0000, 0).0[0], 0x8000_0008);
    assert_ne!(run_cpuid_with(base, 0x8000_0001, 0).0[3] & (1 << 27), 0);
    assert_ne!(run_cpuid_with(base, 0x8000_0007, 0).0[3] & (1 << 8), 0);
    assert_eq!(run_cpuid_with(base, 0x8000_0008, 0).0[0], 48 | (48 << 8));
    assert_eq!(run_cpuid_with(base, 0x1234_5678, 0).0, [0; 4]);
}
