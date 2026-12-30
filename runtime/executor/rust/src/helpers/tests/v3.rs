//! x86-64-v3 冷路径纯 Rust Helper 单元测试（CRC32、F16C、FMA3）。
use super::super::{HelperContext, crc32, f16c, fma};
use crate::{
    backend::Compiler,
    ir::{VectorFmaKind, VectorFmaOrder},
    soft_mmu::SoftMmuMode,
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target, X64AddressWidth, X64FastRound},
};

#[test]
fn crc32_helper_matches_castagnoli_reference() {
    let reference = |mut crc: u32, val: u64, bytes: usize| {
        for byte in val.to_le_bytes().into_iter().take(bytes) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0x82f6_3b78
                } else {
                    crc >> 1
                };
            }
        }
        crc
    };
    let mut frame = Frame::new(Isa::X64);
    let mut ctx = HelperContext::default();
    for (bytes, init, val) in [
        (1usize, 0u32, 0xab_u64),
        (2, 0x2d6e_6356, 0x8765),
        (4, 0x2d6e_6356, 0x1234_5678),
        (8, 0x2d6e_6356, 0xff12_3456_7890_abcd),
    ] {
        ctx.scratch[0] = val;
        ctx.scratch[1] = u64::from(init) | ((bytes as u64) << 32);
        assert_eq!(crc32::helper_crc32(&mut frame, &mut ctx), 0);
        assert_eq!(ctx.scratch[0], u64::from(reference(init, val, bytes)));
    }
}

#[test]
fn f16c_helper_handles_subnormals_rounding_daz_and_snan() {
    // VCVTPH2PS: +0, -0, min subnormal (2^-24), max normal (65504), +Inf, SNaN -> QNaN + IE.
    assert_eq!(f16c::f16_to_f32(0x0000), (0x0000_0000, 0));
    assert_eq!(f16c::f16_to_f32(0x8000), (0x8000_0000, 0));
    assert_eq!(f16c::f16_to_f32(0x0001), (0x3380_0000, 0));
    assert_eq!(f16c::f16_to_f32(0x7bff), (65504.0_f32.to_bits(), 0));
    assert_eq!(f16c::f16_to_f32(0x7c00), (0x7f80_0000, 0));
    assert_eq!(f16c::f16_to_f32(0xfc01), (0xffc0_2000, 1));

    // VCVTPS2PH: imm8[2]=0 overrides MXCSR.RC; imm8[2]=1 uses MXCSR.RC; FTZ ignored, DAZ honored.
    let one_plus = 1.0004883_f32.to_bits(); // 1.0 + 2^-11 (exact tie between 1.0 and 1.0 + 2^-10)
    assert_eq!(f16c::f32_to_f16(one_plus, 0x1f80, 0), (0x3c00, 0x20)); // RN -> even (1.0)
    assert_eq!(f16c::f32_to_f16(one_plus, 0x1f80, 2), (0x3c01, 0x20)); // RP -> 1.0 + 2^-10
    assert_eq!(f16c::f32_to_f16(one_plus, 0x5f80, 4), (0x3c01, 0x20)); // imm8[2]=1 -> MXCSR.RC=RP
    // Overflow: RN -> Inf, RZ -> max finite (0x7bff), OE | PE.
    assert_eq!(
        f16c::f32_to_f16(70000.0_f32.to_bits(), 0x1f80, 0),
        (0x7c00, 0x28)
    );
    assert_eq!(
        f16c::f32_to_f16(70000.0_f32.to_bits(), 0x1f80, 3),
        (0x7bff, 0x28)
    );
    // Subnormal f16 (2^-24) exact even with MXCSR.FTZ=1 (FTZ ignored by VCVTPS2PH).
    assert_eq!(f16c::f32_to_f16(0x3380_0000, 0x9f80, 0), (0x0001, 0));
    // Subnormal f32 input: DAZ=1 -> +0 no flags; DAZ=0 -> DE|UE|PE (+0.0 in RN, 0x0001 in RP).
    assert_eq!(f16c::f32_to_f16(0x0000_0001, 0x1fc0, 0), (0x0000, 0));
    assert_eq!(f16c::f32_to_f16(0x0000_0001, 0x1f80, 0), (0x0000, 0x32));
    assert_eq!(f16c::f32_to_f16(0x0000_0001, 0x1f80, 2), (0x0001, 0x32));
}

#[test]
fn fma_helper_preserves_single_rounding_nan_priority_and_signs() {
    // Single-rounding exactness: (1 + 2^-23) * (1 + 2^-23) - (1 + 2^-22) == 2^-46 (double rounding gives 0).
    let a = (1.0_f32 + f32::from_bits(0x3400_0000)).to_bits();
    let c = (1.0_f32 + f32::from_bits(0x3480_0000)).to_bits();
    assert_eq!(
        fma::fma_f32(
            [a, c, a],
            VectorFmaOrder::FirstThirdSecond,
            false,
            true,
            0x1f80
        ),
        (f32::from_bits(0x2880_0000).to_bits(), 0)
    );
    // Double precision single rounding: (1 + 2^-52)^2 - (1 + 2^-51) == 2^-104.
    let da = 0x3ff0_0000_0000_0001_u64;
    let dc = 0x3ff0_0000_0000_0002_u64;
    assert_eq!(
        fma::fma_f64(
            [da, dc, da],
            VectorFmaOrder::FirstThirdSecond,
            false,
            true,
            0x1f80
        ),
        (0x3970_0000_0000_0000_u64, 0)
    );
    // Intel NaN priority (op1 -> op2 -> op3) with sign preserved even under VFNMSUB!
    let qnan1 = 0x7fc0_0001_u32;
    let qnan2 = 0xffc0_0002_u32;
    assert_eq!(
        fma::fma_f32(
            [qnan1, qnan2, 0x3f80_0000],
            VectorFmaOrder::SecondFirstThird,
            true,
            true,
            0x1f80
        ),
        (qnan1, 0)
    );
    // 0 * Inf + QNaN propagates QNaN without IE on Intel Haswell+.
    assert_eq!(
        fma::fma_f32(
            [qnan2, 0, 0x7f80_0000],
            VectorFmaOrder::SecondThirdFirst,
            false,
            false,
            0x1f80
        ),
        (qnan2, 0)
    );
    // 0 * Inf + finite raises IE and returns -QNaN indefinite.
    assert_eq!(
        fma::fma_f32(
            [0x3f80_0000, 0, 0x7f80_0000],
            VectorFmaOrder::SecondThirdFirst,
            false,
            false,
            0x1f80
        ),
        (0xffc0_0000, 1)
    );
}

#[test]
fn fma_helper_unmasked_xm_preserves_frame() {
    let mut frame = Frame::new(Isa::X64);
    frame.mxcsr = 0x1f00; // unmask IE
    let mut ctx = HelperContext::default();
    ctx.q[0][..4].copy_from_slice(&0x3f80_0000_u32.to_le_bytes());
    ctx.q[1][..4].copy_from_slice(&0u32.to_le_bytes());
    ctx.q[2][..4].copy_from_slice(&0x7f80_0000_u32.to_le_bytes());
    ctx.scratch[0] = fma::encode_args(fma::FmaArgs {
        kind: VectorFmaKind::Add,
        order: VectorFmaOrder::SecondThirdFirst,
        destination: 0,
        second: 1,
        third: 2,
        double: false,
        scalar: true,
        wide: false,
    });
    let before_q0 = ctx.q[0];
    assert_eq!(fma::helper_fma(&mut frame, &mut ctx), 0);
    assert_eq!(ctx.q[0], before_q0);
    assert_eq!(frame.mxcsr, 0x1f00);
    assert_eq!(ctx.scratch[0], 1);
}

#[test]
fn soft_mmu_compiles_gather_clflush_f16c_and_fma_memory_paths() {
    let feat = A64Features::new(false, false);
    let fast = Target::new(feat, feat)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let precise = fast
        .with_x64_fast_nan(false)
        .with_x64_fast_round(X64FastRound::Precise);
    for target in [fast, precise] {
        for bytes in [
            &[0xc4, 0xe2, 0x6d, 0x92, 0x0c, 0xa0][..], // vgatherdps ymm1, [rax+ymm4*4], ymm2
            &[0x66, 0x0f, 0xae, 0x3b][..],             // clflushopt [rbx]
            &[0xc4, 0xe3, 0x7d, 0x1d, 0x0b, 0x00][..], // vcvtps2ph [rbx], ymm1, 0
            &[0xc4, 0xe2, 0x7d, 0x13, 0x13][..],       // vcvtph2ps ymm2, [rbx]
            &[0xc4, 0xe2, 0xf5, 0xa8, 0x03][..],       // vfmadd213pd ymm0, ymm1, [rbx]
            &[0xc5, 0xff, 0xf0, 0x53, 0x01][..],       // vlddqu ymm2, [rbx+1]
        ] {
            let artifact = Compiler::compile_with(
                Source::new(Isa::X64, 0x1000, bytes).unwrap(),
                target,
                SoftMmuMode::SingleStep,
            )
            .unwrap_or_else(|e| panic!("Soft-MMU compile failed bytes={bytes:02x?}: {e}"));
            assert!(!artifact.code().is_empty());
        }
    }
}
