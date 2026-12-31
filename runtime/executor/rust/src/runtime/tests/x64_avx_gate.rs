//! `EXECUTION_CPU_DISABLE_AVX` / `EXECUTION_CPU_DISABLE_AVX2` 编译期 `#UD` 特性门控测试。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, state};
use super::*;

fn run_with(
    target: crate::target::Target,
    bytes: &[u8],
    init: impl FnOnce(&mut Fixture, &mut Frame),
) -> (Stop, Frame) {
    let mut fixture = Fixture::new(CAPACITY);
    fixture.write_bytes(SLOT as usize, &[0; 1024]);
    let mut frame = state(&fixture);
    frame.gpr[3] = SLOT;
    init(&mut fixture, &mut frame);
    let code = fixture.publish(Fixture::artifact(PC, bytes, target));
    let stop = fixture.execute(&code, &mut frame);
    (stop, frame)
}

fn assert_ud(target: crate::target::Target, label: &str, bytes: &[u8]) {
    let (stop, frame) = run_with(target, bytes, |_, f| {
        f.gpr[1] = 0;
        f.q[16] = [0x66; 16];
    });
    let Stop::Fault(fault) = stop else {
        panic!("{label}: expected #UD, got {stop:?}");
    };
    assert_eq!(fault.signal(), libc::SIGILL, "{label}");
    assert_eq!(fault.code(), 1, "{label}: ILL_ILLOPC expected");
    assert_eq!(
        frame.pc, PC,
        "{label}: pc must stay at faulting instruction"
    );
    assert_eq!(frame.q[16], [0x66; 16], "{label}: YMM high must not mutate");
}

fn assert_ok(target: crate::target::Target, label: &str, bytes: &[u8]) -> Frame {
    let (stop, frame) = run_with(target, bytes, |_, f| {
        f.gpr[1] = 0;
        f.q[1] = [1; 16];
        f.q[2] = [2; 16];
        f.q[16] = [0x66; 16];
    });
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough), "{label}");
    assert_eq!(frame.pc, PC + bytes.len() as u64, "{label}");
    frame
}

#[test]
fn disable_avx_faults_avx1_avx2_fma_and_fused_vucomiss_while_keeping_bmi() {
    let no_avx = target().with_x64_cpu_features(asl_abi_shim::EXECUTION_CPU_DISABLE_AVX);
    let avx_and_above: &[(&str, &[u8])] = &[
        ("xgetbv", &[0x0f, 0x01, 0xd0]),
        ("vzeroupper", &[0xc5, 0xf8, 0x77]),
        ("vaddps_ymm", &[0xc5, 0xf4, 0x58, 0xc2]),
        ("vpaddd_xmm", &[0xc5, 0xf1, 0xfe, 0xc2]),
        ("vptest_ymm", &[0xc4, 0xe2, 0x7d, 0x17, 0xc1]),
        ("vcvtph2ps_xmm", &[0xc4, 0xe2, 0x79, 0x13, 0xc1]),
        ("vbroadcastss_mem", &[0xc4, 0xe2, 0x7d, 0x18, 0x03]),
        ("vstmxcsr", &[0xc5, 0xf8, 0xae, 0x1b]),
        ("vpaddd_ymm", &[0xc5, 0xf5, 0xfe, 0xc2]),
        ("vfmadd231ss", &[0xc4, 0xe2, 0x71, 0xb9, 0xc2]),
        ("vpblendd_xmm", &[0xc4, 0xe3, 0x71, 0x02, 0xc2, 0x05]),
        ("vbroadcastss_reg", &[0xc4, 0xe2, 0x79, 0x18, 0xc1]),
        ("vpermd_ymm", &[0xc4, 0xe2, 0x75, 0x36, 0xc2]),
        ("vmovntdqa_ymm", &[0xc4, 0xe2, 0x7d, 0x2a, 0x03]),
        ("vpgatherdd_xmm", &[0xc4, 0xe2, 0x69, 0x90, 0x04, 0x8b]),
    ];
    for &(label, bytes) in avx_and_above {
        assert_ud(no_avx, label, bytes);
    }

    // 确认 fast_nan 下 VUCOMISS + JE 融合不会绕过 #UD 门控。
    let fused_vucomiss = [0xc5, 0xf8, 0x2e, 0xc1, 0x74, 0x02, 0x90, 0x90];
    assert_ud(
        no_avx.with_x64_fast_nan(true),
        "fused_vucomiss",
        &fused_vucomiss,
    );

    // BMI1/BMI2 同样使用 VEX 编码但独立于 AVX，DISABLE_AVX 下必须照常执行。
    let (stop, frame) = run_with(no_avx, &[0xc4, 0xe2, 0x70, 0xf2, 0xc2], |_, f| {
        // andn eax, ecx, edx => ~0x0f & 0xff = 0xf0
        f.gpr[1] = 0x0f;
        f.gpr[2] = 0xff;
    });
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
    assert_eq!(frame.gpr[0], 0xf0);

    let (stop, frame) = run_with(no_avx, &[0xc4, 0xe3, 0x7b, 0xf0, 0xc2, 0x04], |_, f| {
        // rorx eax, edx, 4
        f.gpr[2] = 0x1234_5678;
    });
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
    assert_eq!(frame.gpr[0], 0x8123_4567);

    let (stop, frame) = run_with(no_avx, &[0xc4, 0xe2, 0x71, 0xf7, 0xc2], |_, f| {
        // shlx eax, edx, ecx
        f.gpr[1] = 3;
        f.gpr[2] = 5;
    });
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
    assert_eq!(frame.gpr[0], 40);
}

#[test]
fn disable_avx2_allows_avx1_f16c_and_faults_avx2_and_fma() {
    let avx1 = target().with_x64_cpu_features(asl_abi_shim::EXECUTION_CPU_DISABLE_AVX2);
    let avx1_ok: &[(&str, &[u8])] = &[
        ("xgetbv", &[0x0f, 0x01, 0xd0]),
        ("vzeroupper", &[0xc5, 0xf8, 0x77]),
        ("vaddps_ymm", &[0xc5, 0xf4, 0x58, 0xc2]),
        ("vpaddd_xmm", &[0xc5, 0xf1, 0xfe, 0xc2]),
        ("vptest_ymm", &[0xc4, 0xe2, 0x7d, 0x17, 0xc1]),
        ("vcvtph2ps_xmm", &[0xc4, 0xe2, 0x79, 0x13, 0xc1]),
        ("vbroadcastss_mem", &[0xc4, 0xe2, 0x7d, 0x18, 0x03]),
        ("vmovntdqa_xmm", &[0xc4, 0xe2, 0x79, 0x2a, 0x03]),
        ("vstmxcsr", &[0xc5, 0xf8, 0xae, 0x1b]),
    ];
    for &(label, bytes) in avx1_ok {
        assert_ok(avx1, label, bytes);
    }

    let avx2_and_fma: &[(&str, &[u8])] = &[
        ("vpaddd_ymm", &[0xc5, 0xf5, 0xfe, 0xc2]),
        ("vfmadd231ss", &[0xc4, 0xe2, 0x71, 0xb9, 0xc2]),
        ("vpblendd_xmm", &[0xc4, 0xe3, 0x71, 0x02, 0xc2, 0x05]),
        ("vbroadcastss_reg", &[0xc4, 0xe2, 0x79, 0x18, 0xc1]),
        ("vpermd_ymm", &[0xc4, 0xe2, 0x75, 0x36, 0xc2]),
        ("vmovntdqa_ymm", &[0xc4, 0xe2, 0x7d, 0x2a, 0x03]),
        ("vpgatherdd_xmm", &[0xc4, 0xe2, 0x69, 0x90, 0x04, 0x8b]),
    ];
    for &(label, bytes) in avx2_and_fma {
        assert_ud(avx1, label, bytes);
        assert_ok(target(), label, bytes);
    }
}

#[test]
fn disable_avx_preserves_multi_bb_fallback_path_and_omits_ymm_feature_flag() {
    let no_avx = target().with_x64_cpu_features(asl_abi_shim::EXECUTION_CPU_DISABLE_AVX);
    // test eax, eax; jz +4 (skip); vaddps ymm0, ymm1, ymm2; addps xmm0, xmm1
    let bytes = [
        0x85, 0xc0, // PC+0: test eax, eax
        0x74, 0x04, // PC+2: jz PC+8
        0xc5, 0xf4, 0x58, 0xc2, // PC+4: vaddps ymm0, ymm1, ymm2
        0x0f, 0x58, 0xc1, // PC+8: addps xmm0, xmm1
    ];
    let artifact = Fixture::artifact(PC, &bytes, no_avx);
    assert_eq!(
        artifact.x64_features() & Frame::X64_FEATURE_YMM,
        0,
        "gated-off AVX block must not advertise YMM usage"
    );

    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.publish(artifact);

    // eax = 0：绕过 vaddps，多基本块落回 SSE addps 路径正常执行。
    let mut skip_frame = state(&fixture);
    skip_frame.gpr[0] = 0;
    skip_frame.q[0][..4].copy_from_slice(&1.5f32.to_le_bytes());
    skip_frame.q[1][..4].copy_from_slice(&2.25f32.to_le_bytes());
    assert_eq!(
        fixture.execute(&code, &mut skip_frame),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(skip_frame.pc, PC + bytes.len() as u64);
    assert_eq!(
        f32::from_le_bytes(skip_frame.q[0][..4].try_into().unwrap()),
        3.75
    );

    // eax = 1：进入 vaddps 分支并在 PC+4 处精确触发 #UD。
    let mut hit_frame = state(&fixture);
    hit_frame.gpr[0] = 1;
    let Stop::Fault(fault) = fixture.execute(&code, &mut hit_frame) else {
        panic!("expected #UD when entering gated vaddps branch");
    };
    assert_eq!(fault.signal(), libc::SIGILL);
    assert_eq!(fault.code(), 1);
    assert_eq!(hit_frame.pc, PC + 4);
}
