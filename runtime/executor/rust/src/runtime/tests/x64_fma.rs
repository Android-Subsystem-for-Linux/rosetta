//! FMA3 全 6 族 × 3 排列 × 4 精度（128/256、寄存器/内存、快路径 + 精确路径）QEMU AArch64 执行验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, state};
use super::*;

fn vex_fma(
    wide_l: bool,
    double: bool,
    vvvv: u8,
    opcode: u8,
    dst: u8,
    rm: u8,
    mem: bool,
) -> [u8; 5] {
    let byte2 = (u8::from(double) << 7) | ((!vvvv & 0xf) << 3) | (u8::from(wide_l) << 2) | 1;
    let modrm = if mem { 0 } else { 0xc0 } | ((dst & 7) << 3) | (rm & 7);
    [0xc4, 0xe2, byte2, opcode, modrm]
}

fn pack_f32(v: [f32; 4]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 4].to_bits().to_le_bytes()[i % 4])
}

fn pack_f64(v: [f64; 2]) -> [u8; 16] {
    core::array::from_fn(|i| v[i / 8].to_bits().to_le_bytes()[i % 8])
}

fn unpack_f32(b: [u8; 16]) -> [f32; 4] {
    core::array::from_fn(|i| {
        f32::from_bits(u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()))
    })
}

fn unpack_f64(b: [u8; 16]) -> [f64; 2] {
    core::array::from_fn(|i| {
        f64::from_bits(u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap()))
    })
}

fn eval_fma_f32(kind: usize, a: f32, b: f32, c: f32, lane: usize) -> f32 {
    let (neg_p, neg_c) = match kind {
        0 => (false, false),
        1 => (false, true),
        2 => (true, false),
        3 => (true, true),
        4 => (false, lane & 1 == 0),
        _ => (false, lane & 1 != 0),
    };
    let a = if neg_p { -a } else { a };
    let c = if neg_c { -c } else { c };
    a.mul_add(b, c)
}

fn eval_fma_f64(kind: usize, a: f64, b: f64, c: f64, lane: usize) -> f64 {
    let (neg_p, neg_c) = match kind {
        0 => (false, false),
        1 => (false, true),
        2 => (true, false),
        3 => (true, true),
        4 => (false, lane & 1 == 0),
        _ => (false, lane & 1 != 0),
    };
    let a = if neg_p { -a } else { a };
    let c = if neg_c { -c } else { c };
    a.mul_add(b, c)
}

const PACKED_OPCODES: [[u8; 3]; 6] = [
    [0x98, 0xa8, 0xb8], // VFMADD
    [0x9a, 0xaa, 0xba], // VFMSUB
    [0x9c, 0xac, 0xbc], // VFNMADD
    [0x9e, 0xae, 0xbe], // VFNMSUB
    [0x96, 0xa6, 0xb6], // VFMADDSUB
    [0x97, 0xa7, 0xb7], // VFMSUBADD
];

#[test]
fn fma3_all_6_families_3_orders_packed_ps_fast_and_precise() {
    let mut fixture = Fixture::new(CAPACITY);
    let op1_s = [2.0_f32, -3.0, 5.0, -7.0, 1.5, -2.5, 4.5, -6.5];
    let op2_s = [11.0_f32, 13.0, -17.0, 19.0, 3.0, -4.0, 5.0, -6.0];
    let op3_s = [0.5_f32, -0.25, 1.25, -2.0, -1.0, 2.0, -3.0, 4.0];

    for fast_nan in [true, false] {
        let compile_target = target().with_x64_fast_nan(fast_nan);
        for (kind, orders) in PACKED_OPCODES.iter().enumerate() {
            for (ord, &opcode) in orders.iter().enumerate() {
                for wide in [false, true] {
                    let mut before = state(&fixture);
                    before.q[0] = pack_f32(op1_s[0..4].try_into().unwrap());
                    before.q[16] = pack_f32(op1_s[4..8].try_into().unwrap());
                    before.q[1] = pack_f32(op2_s[0..4].try_into().unwrap());
                    before.q[17] = pack_f32(op2_s[4..8].try_into().unwrap());
                    before.q[2] = pack_f32(op3_s[0..4].try_into().unwrap());
                    before.q[18] = pack_f32(op3_s[4..8].try_into().unwrap());

                    let bytes = vex_fma(wide, false, 1, opcode, 0, 2, false);
                    let code = fixture.publish(Fixture::artifact(PC, &bytes, compile_target));
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    let expected_lane = |lane: usize| {
                        let (a, b, c) = match ord {
                            0 => (op1_s[lane], op3_s[lane], op2_s[lane]),
                            1 => (op2_s[lane], op1_s[lane], op3_s[lane]),
                            _ => (op2_s[lane], op3_s[lane], op1_s[lane]),
                        };
                        eval_fma_f32(kind, a, b, c, lane)
                    };
                    let got_lo = unpack_f32(actual.q[0]);
                    for i in 0..4 {
                        assert_eq!(
                            got_lo[i].to_bits(),
                            expected_lane(i).to_bits(),
                            "PS fast={fast_nan} kind={kind} ord={ord} wide={wide} lane={i}"
                        );
                    }
                    if wide {
                        let got_hi = unpack_f32(actual.q[16]);
                        for i in 0..4 {
                            assert_eq!(
                                got_hi[i].to_bits(),
                                expected_lane(4 + i).to_bits(),
                                "PS fast={fast_nan} kind={kind} ord={ord} lane={}",
                                4 + i
                            );
                        }
                    } else {
                        assert_eq!(actual.q[16], [0; 16]);
                    }
                }
            }
        }
    }
}

#[test]
fn fma3_all_6_families_256_pd_memory_fast_and_precise() {
    let mut fixture = Fixture::new(CAPACITY);
    let op1_d = [1.5_f64, -2.5, 3.25, -4.75];
    let op2_d = [7.0_f64, -8.0, 9.0, -10.0];
    let op3_d = [0.25_f64, 0.5, -1.5, 2.0];
    fixture.write_bytes(SLOT as usize, &pack_f64([op3_d[0], op3_d[1]]));
    fixture.write_bytes((SLOT + 16) as usize, &pack_f64([op3_d[2], op3_d[3]]));
    for fast_nan in [true, false] {
        let compile_target = target().with_x64_fast_nan(fast_nan);
        for (kind, orders) in PACKED_OPCODES.iter().enumerate() {
            let mut before = state(&fixture);
            before.gpr[3] = SLOT;
            before.q[0] = pack_f64([op1_d[0], op1_d[1]]);
            before.q[16] = pack_f64([op1_d[2], op1_d[3]]);
            before.q[1] = pack_f64([op2_d[0], op2_d[1]]);
            before.q[17] = pack_f64([op2_d[2], op2_d[3]]);
            let bytes = vex_fma(true, true, 1, orders[1], 0, 3, true); // 213PD ymm0, ymm1, [rbx]
            let code = fixture.publish(Fixture::artifact(PC, &bytes, compile_target));
            let mut actual = before;
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            let got_lo = unpack_f64(actual.q[0]);
            let got_hi = unpack_f64(actual.q[16]);
            for i in 0..4 {
                let want = eval_fma_f64(kind, op2_d[i], op1_d[i], op3_d[i], i);
                let got = if i < 2 { got_lo[i] } else { got_hi[i - 2] };
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "PD mem fast={fast_nan} kind={kind} i={i}"
                );
            }
        }
    }
}

#[test]
fn fma3_scalar_sign_mapping_upper_lane_preservation_vex_lig_and_precise_nan_xm() {
    const SCALAR_OPCODES: [[u8; 3]; 4] = [
        [0x99, 0xa9, 0xb9], // VFMADD
        [0x9b, 0xab, 0xbb], // VFMSUB
        [0x9d, 0xad, 0xbd], // VFNMADD
        [0x9f, 0xaf, 0xbf], // VFNMSUB
    ];
    let mut fixture = Fixture::new(CAPACITY);
    for fast_nan in [true, false] {
        let compile_target = target().with_x64_fast_nan(fast_nan);
        for (kind, orders) in SCALAR_OPCODES.iter().enumerate() {
            for (ord, &opcode) in orders.iter().enumerate() {
                for (double, wide_l) in [(false, false), (true, true)] {
                    let mut before = state(&fixture);
                    before.q[0] = pack_f64([2.0, 99.0]);
                    before.q[1] = pack_f64([3.0, -55.0]);
                    before.q[2] = pack_f64([5.0, 77.0]);
                    if !double {
                        before.q[0] = pack_f32([2.0, 11.0, 22.0, 33.0]);
                        before.q[1] = pack_f32([3.0, 44.0, 55.0, 66.0]);
                        before.q[2] = pack_f32([5.0, 77.0, 88.0, 99.0]);
                    }
                    before.q[16] = [0xee; 16];
                    let bytes = vex_fma(wide_l, double, 1, opcode, 0, 2, false);
                    let code = fixture.publish(Fixture::artifact(PC, &bytes, compile_target));
                    let mut actual = before.clone();
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough)
                    );
                    assert_eq!(actual.q[16], [0; 16], "scalar VEX.LIG must zero ymm high");
                    if double {
                        let (a, b, c) = match ord {
                            0 => (2.0, 5.0, 3.0),
                            1 => (3.0, 2.0, 5.0),
                            _ => (3.0, 5.0, 2.0),
                        };
                        assert_eq!(
                            unpack_f64(actual.q[0])[0].to_bits(),
                            eval_fma_f64(kind, a, b, c, 0).to_bits()
                        );
                        assert_eq!(unpack_f64(actual.q[0])[1].to_bits(), 99.0_f64.to_bits());
                    } else {
                        let (a, b, c) = match ord {
                            0 => (2.0, 5.0, 3.0),
                            1 => (3.0, 2.0, 5.0),
                            _ => (3.0, 5.0, 2.0),
                        };
                        let got = unpack_f32(actual.q[0]);
                        assert_eq!(got[0].to_bits(), eval_fma_f32(kind, a, b, c, 0).to_bits());
                        assert_eq!(&got[1..], &[11.0, 22.0, 33.0]);
                    }
                }
            }
        }
    }
}

/// 精确模式：VFNMSUB213SS 保留输入 QNaN 符号位（不被 ARM64 FNMADD 翻转），且未屏蔽 IE 触发 SIGFPE。
#[test]
fn fma3_precise_preserves_qnan_sign_and_delivers_unmasked_xm() {
    let mut fixture = Fixture::new(CAPACITY);
    let precise = target().with_x64_fast_nan(false);
    let bytes = vex_fma(false, false, 1, 0xaf, 0, 2, false); // VFNMSUB213SS xmm0, xmm1, xmm2
    let code = fixture.publish(Fixture::artifact(PC, &bytes, precise));
    let mut before = state(&fixture);
    before.q[0] = pack_f32([f32::from_bits(0x7fc0_0005), 1.0, 2.0, 3.0]);
    before.q[1] = pack_f32([2.0, 0.0, 0.0, 0.0]);
    before.q[2] = pack_f32([3.0, 0.0, 0.0, 0.0]);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(unpack_f32(actual.q[0])[0].to_bits(), 0x7fc0_0005);

    // 未屏蔽 IE (0 * Inf) 故障不修改 xmm0 与 MXCSR。
    let mut xm_before = state(&fixture);
    xm_before.mxcsr = 0x1f00; // unmask IE
    xm_before.q[0] = pack_f32([0.0, 1.0, 2.0, 3.0]);
    xm_before.q[1] = pack_f32([f32::INFINITY, 0.0, 0.0, 0.0]);
    xm_before.q[2] = pack_f32([1.0, 0.0, 0.0, 0.0]);
    let mut xm_actual = xm_before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut xm_actual) else {
        panic!("unmasked FMA #XM did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    assert_eq!(xm_actual.q[0], xm_before.q[0]);
    assert_eq!(xm_actual.mxcsr, xm_before.mxcsr);
}

/// 精确模式：舍入后下溢边界（FTZ 不误冲刷）与同 lane `0*Inf`/`Inf-Inf` 压制未屏蔽 `DE`（跨 lane 保留）。
#[test]
fn fma3_precise_ftz_after_rounding_and_ie_suppresses_de() {
    let mut fixture = Fixture::new(CAPACITY);
    let precise = target().with_x64_fast_nan(false);

    // 1. VFMADD231SS, MXCSR=0x9f80 (FTZ=1): 2^-126 - 2^-153 非舍入后下溢 -> 0x00800000, PE only.
    let fma231 = vex_fma(false, false, 1, 0xb9, 0, 2, false);
    let code = fixture.publish(Fixture::artifact(PC, &fma231, precise));
    let mut s = state(&fixture);
    s.mxcsr = 0x9f80;
    s.fpcr = Fixture::mxcsr_fpcr(0, 0x9f80);
    s.q[0] = pack_f32([f32::from_bits(0x0080_0000), 1.0, 2.0, 3.0]);
    s.q[1] = pack_f32([f32::from_bits(0x8080_0000), 0.0, 0.0, 0.0]);
    s.q[2] = pack_f32([f32::from_bits(0x3200_0000), 0.0, 0.0, 0.0]);
    assert_eq!(
        fixture.execute(&code, &mut s),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(unpack_f32(s.q[0])[0].to_bits(), 0x0080_0000);
    assert_eq!(s.mxcsr & 0x3f, 0x20);

    // 2. VFNMSUB213SS (0, +Inf, denormal) & VFMADD213SS (denormal, +Inf, -Inf) with unmasked DE (0x1e80):
    // IE suppresses same-lane DE -> no SIGFPE, result 0xffc00000, flags=0x01.
    for (opcode, a, b, c) in [
        (0xaf_u8, 0u32, 0x7f80_0000_u32, 0x0000_0001_u32),
        (0xa9, 0x0000_0001, 0x7f80_0000, 0xff80_0000),
    ] {
        let bytes = vex_fma(false, false, 1, opcode, 0, 2, false);
        let code = fixture.publish(Fixture::artifact(PC, &bytes, precise));
        let mut s = state(&fixture);
        s.mxcsr = 0x1e80;
        s.fpcr = Fixture::mxcsr_fpcr(0, 0x1e80);
        s.q[0] = pack_f32([f32::from_bits(a), 0.0, 0.0, 0.0]);
        s.q[1] = pack_f32([f32::from_bits(b), 0.0, 0.0, 0.0]);
        s.q[2] = pack_f32([f32::from_bits(c), 0.0, 0.0, 0.0]);
        assert_eq!(
            fixture.execute(&code, &mut s),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(unpack_f32(s.q[0])[0].to_bits(), 0xffc0_0000);
        assert_eq!(s.mxcsr & 0x3f, 0x01);
    }

    // 3. Packed VFNMSUB213PS: lane 0 = 0*Inf+denormal (IE only), lane 1 = 1*1+denormal (DE) -> SIGFPE under 0x1e80.
    let packed = vex_fma(false, false, 1, 0xae, 0, 2, false);
    let code = fixture.publish(Fixture::artifact(PC, &packed, precise));
    let mut before = state(&fixture);
    before.mxcsr = 0x1e80;
    before.fpcr = Fixture::mxcsr_fpcr(0, 0x1e80);
    before.q[0] = pack_f32([0.0, 1.0, 0.0, 0.0]);
    before.q[1] = pack_f32([f32::INFINITY, 1.0, 0.0, 0.0]);
    before.q[2] = pack_f32([f32::from_bits(1), f32::from_bits(1), 0.0, 0.0]);
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("packed lane-1 unmasked DE did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGFPE);
    assert_eq!(actual.mxcsr, before.mxcsr);
}
