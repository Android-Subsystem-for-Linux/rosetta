//! 纯 Rust 冷路径 Helper 宿主可运行单元测试（覆盖 80 位 x87、PCMP*STR*、SHA、128÷64、PDEP/PEXT、CPUID）。
mod v3;

use super::{
    HelperContext,
    cpuid::{self, CAPS_AES, CAPS_AVX, CAPS_AVX2, CAPS_PMULL},
    divide, hash, permute, string_compare,
    x87::{
        self, EXC_DE, EXC_IE, EXC_OE, EXC_PE, EXC_UE, EXC_ZE, Ext80, encode_binary, encode_compare,
        encode_load_constant, encode_load_integer, encode_load_memory, encode_load_stack,
        encode_store_integer, encode_store_memory, encode_store_stack,
    },
    x87_arith, x87_convert,
};
use crate::{
    ir::{StringCompareResult, VectorHash, Width, X87Binary, X87Constant, X87Width},
    source::Isa,
    state::Frame,
};

fn set_slot(frame: &mut Frame, slot: usize, sig: u64, exp: u16, tag: u64) {
    frame.x87[slot] = [0; 16];
    frame.x87[slot][..8].copy_from_slice(&sig.to_le_bytes());
    frame.x87[slot][8..10].copy_from_slice(&exp.to_le_bytes());
    let shift = 32 + slot * 2;
    frame.x87_status = (frame.x87_status & !(3u64 << shift)) | (tag << shift);
}

fn read_slot(frame: &Frame, slot: usize) -> (u64, u16, u64) {
    let raw = &frame.x87[slot];
    let sig = u64::from_le_bytes(raw[..8].try_into().unwrap());
    let exp = u16::from_le_bytes(raw[8..10].try_into().unwrap());
    let tag = (frame.x87_status >> (32 + slot * 2)) & 3;
    (sig, exp, tag)
}

#[test]
fn cpuid_leaves_match_x64_feature_model() {
    let mut frame = Frame::new(Isa::X64);
    let mut ctx = HelperContext::default();
    let full = u64::from(CAPS_AVX | CAPS_AVX2 | CAPS_AES | CAPS_PMULL);

    ctx.gpr[0] = 0;
    ctx.scratch[0] = full;
    assert_eq!(cpuid::helper_cpuid(&mut frame, &mut ctx), 0);
    assert_eq!(
        [ctx.gpr[0], ctx.gpr[3], ctx.gpr[1], ctx.gpr[2]],
        [0x0d, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]
    );

    // Leaf 1 with full caps: PCLMULQDQ(1), FMA(12), AES(25), XSAVE(26), OSXSAVE(27), AVX(28), F16C(29).
    ctx.gpr[0] = 1;
    ctx.scratch[0] = full;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_ne!(ctx.gpr[2] & (1 << 26), 0);
    let expected_ecx =
        (1 << 1) | (1 << 12) | (1 << 25) | (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);
    assert_eq!(ctx.gpr[1] & expected_ecx, expected_ecx);

    // Leaf 7 ECX=0: BMI1(3), AVX2(5), BMI2(8), CLFLUSHOPT(23), SHA(29); ECX=1 -> 0.
    ctx.gpr[0] = 7;
    ctx.gpr[1] = 0;
    ctx.scratch[0] = full;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!(
        ctx.gpr[3],
        (1 << 3) | (1 << 5) | (1 << 8) | (1 << 23) | (1 << 29)
    );
    ctx.gpr[0] = 7;
    ctx.gpr[1] = 1;
    ctx.scratch[0] = full;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!([ctx.gpr[0], ctx.gpr[1], ctx.gpr[2], ctx.gpr[3]], [0; 4]);

    // Leaf 0xD subleaves 0, 1 (XSAVEOPT), 2 (YMM).
    for (subleaf, expected) in [
        (0u64, [7u64, 832, 832, 0]),
        (1, [1, 0, 0, 0]),
        (2, [256, 576, 0, 0]),
        (3, [0, 0, 0, 0]),
    ] {
        ctx.gpr[0] = 0x0d;
        ctx.gpr[1] = subleaf;
        ctx.scratch[0] = full;
        cpuid::helper_cpuid(&mut frame, &mut ctx);
        assert_eq!(
            [ctx.gpr[0], ctx.gpr[3], ctx.gpr[1], ctx.gpr[2]],
            expected,
            "subleaf={subleaf}"
        );
    }

    // Extended leaves: RDTSCP (bit 27) + address width + unknown leaf.
    ctx.gpr[0] = 0x8000_0001;
    ctx.scratch[0] = full;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_ne!(ctx.gpr[2] & (1 << 27), 0);
    ctx.gpr[0] = 0x8000_0008;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!(ctx.gpr[0], 48 | (48 << 8));
    ctx.gpr[0] = 0xdead_beef;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!([ctx.gpr[0], ctx.gpr[1], ctx.gpr[2], ctx.gpr[3]], [0; 4]);
}

#[test]
fn cpuid_disable_avx_clears_avx_and_xsave_leaves() {
    let mut frame = Frame::new(Isa::X64);
    let mut ctx = HelperContext::default();
    let expected_ecx =
        (1 << 1) | (1 << 12) | (1 << 25) | (1 << 26) | (1 << 27) | (1 << 28) | (1 << 29);

    // DISABLE_AVX (caps=0): Leaf 0 max=7, Leaf 1 clears AVX/FMA/XSAVE/OSXSAVE/F16C/AES/PCLMUL,
    // Leaf 7 clears AVX2 while keeping BMI1/BMI2/CLFLUSHOPT/SHA, Leaf 0xD returns [0; 4].
    ctx.gpr[0] = 0;
    ctx.scratch[0] = 0;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!(ctx.gpr[0], 7);
    ctx.gpr[0] = 1;
    ctx.scratch[0] = 0;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!(ctx.gpr[1] & expected_ecx, 0);
    ctx.gpr[0] = 7;
    ctx.gpr[1] = 0;
    ctx.scratch[0] = 0;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!(ctx.gpr[3], (1 << 3) | (1 << 8) | (1 << 23) | (1 << 29));
    ctx.gpr[0] = 0x0d;
    ctx.gpr[1] = 0;
    ctx.scratch[0] = 0;
    cpuid::helper_cpuid(&mut frame, &mut ctx);
    assert_eq!([ctx.gpr[0], ctx.gpr[1], ctx.gpr[2], ctx.gpr[3]], [0; 4]);
}

#[test]
fn permute_deposit_and_extract_match_bit_specification() {
    let values = [0u64, 1, 0x55, 0xaa, 0x0f0f, 0xdead_beef, 1 << 63, u64::MAX];
    for &src in &values {
        for &mask in &values {
            let (mut dep, mut ext, mut idx) = (0u64, 0u64, 0u32);
            for bit in 0..64u32 {
                if (mask >> bit) & 1 != 0 {
                    dep |= ((src >> idx) & 1) << bit;
                    ext |= ((src >> bit) & 1) << idx;
                    idx += 1;
                }
            }
            assert_eq!(
                permute::deposit(src, mask),
                dep,
                "src={src:#x} mask={mask:#x}"
            );
            assert_eq!(
                permute::extract(src, mask),
                ext,
                "src={src:#x} mask={mask:#x}"
            );
        }
    }
}

#[test]
fn divide128_covers_exact_quotients_and_overflow_boundaries() {
    assert_eq!(
        divide::divide128_unsigned(10, 1, 3),
        Some((0x5555_5555_5555_5558, 2))
    );
    assert_eq!(divide::divide128_unsigned(0, 5, 5), None);
    assert_eq!(divide::divide128_unsigned(1, 0, 0), None);
    assert_eq!(
        divide::divide128_unsigned(u64::MAX, u64::MAX - 1, u64::MAX),
        Some((u64::MAX, u64::MAX - 1))
    );

    assert_eq!(
        divide::divide128_signed(10, 1, 3),
        Some((0x5555_5555_5555_5558, 2))
    );
    assert_eq!(divide::divide128_signed(1 << 63, u64::MAX, u64::MAX), None); // i64::MIN / -1
    assert_eq!(divide::divide128_signed(0, 1u64 << 63, u64::MAX), None); // i128::MIN / -1
    assert_eq!(
        divide::divide128_signed((-10i64) as u64, u64::MAX, 3),
        Some(((-3i64) as u64, (-1i64) as u64))
    );
    assert_eq!(divide::divide128_signed(10, 0, 0), None);
}

#[test]
fn hash_helpers_match_sha1_and_sha256_reference_vectors() {
    let mut frame = Frame::new(Isa::X64);
    let mut ctx = HelperContext::default();
    let to_bytes = |w: [u32; 4]| -> [u8; 16] {
        let mut out = [0u8; 16];
        for (i, v) in w.into_iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    };
    let a = [0x1032_5476u32, 0x98ba_dcfe, 0xefcd_ab89, 0x6745_2301];
    let b = [1u32, 2, 3, 4];
    let msg = [0x8000_0000u32, 0x0123_4567, 0, 0xffff_ffff];
    ctx.q[2] = to_bytes(a);
    ctx.q[16] = to_bytes(b); // memory-loaded q16
    ctx.q[0] = to_bytes(msg);
    ctx.scratch[0] = hash::encode_args(VectorHash::Sha1NextE, 2, 2, 16, 0);
    assert_eq!(hash::helper_hash(&mut frame, &mut ctx), 0);
    let expected = to_bytes([b[0], b[1], b[2], b[3].wrapping_add(a[3].rotate_left(30))]);
    assert_eq!(ctx.q[2], expected);

    ctx.q[2] = to_bytes(a);
    ctx.q[3] = to_bytes(b);
    ctx.scratch[0] = hash::encode_args(VectorHash::Sha256Rounds2, 2, 2, 3, 0);
    assert_eq!(hash::helper_hash(&mut frame, &mut ctx), 0);
    // FIPS 180-4 SHA-256 2-round compression on [H,G,D,C]=a, [F,E,B,A]=b, wk=msg[0..2].
    assert_eq!(
        ctx.q[2],
        to_bytes([0x20fa_ddfb, 0x2fac_4f24, 0x314d_4274, 0xf362_3659])
    );
}

#[test]
fn string_compare_covers_all_modes_polarities_and_flags() {
    let mut frame = Frame::new(Isa::X64);
    frame.flags = 0xed7;
    let mut ctx = HelperContext::default();
    ctx.q[0] = *b"This is a string";
    ctx.q[1] = *b"is\0             ";
    ctx.deferred = [1, 2, 3, 4];
    ctx.scratch[0] =
        string_compare::encode_args(true, StringCompareResult::Index, 0, 1, 0x00, false);
    assert_eq!(
        string_compare::helper_string_compare(&mut frame, &mut ctx),
        0
    );
    assert_eq!(ctx.gpr[1], 0);
    assert_eq!(ctx.deferred, [0; 4]);
    assert_eq!(frame.deferred, [0; 4]);
    assert_eq!(frame.flags & 0x8d5, 1 | (1 << 6) | (1 << 11)); // CF=1, ZF=1, SF=0, OF=1

    // Explicit ordered substring with negative length clamping and i32::MIN safety.
    ctx.gpr[0] = (i32::MIN as u32) as u64;
    ctx.gpr[2] = (-2i32 as u32) as u64;
    ctx.scratch[0] =
        string_compare::encode_args(false, StringCompareResult::Index, 0, 1, 0x0c, false);
    string_compare::helper_string_compare(&mut frame, &mut ctx);
    assert_eq!(ctx.gpr[1], 16);
    assert_eq!(frame.flags & 0x8d5, 1 << 6); // CF=0, ZF=1, SF=0, OF=0

    // VEX VPCMPISTRM zeroes YMM0[255:128] (frame.q[16]) while legacy PCMPISTRM preserves it.
    frame.q[16] = [0xaa; 16];
    ctx.scratch[0] =
        string_compare::encode_args(true, StringCompareResult::Mask, 0, 1, 0x00, false);
    string_compare::helper_string_compare(&mut frame, &mut ctx);
    assert_eq!(frame.q[16], [0xaa; 16]);
    ctx.scratch[0] = string_compare::encode_args(true, StringCompareResult::Mask, 0, 1, 0x00, true);
    string_compare::helper_string_compare(&mut frame, &mut ctx);
    assert_eq!(frame.q[16], [0; 16]);
}

#[test]
fn x87_precision_control_avoids_double_rounding_and_sets_c1() {
    // 1.0 + (1.0 + 2^-23) = 2.0 + 2^-23; PC=0(24-bit) rounds, PC=2/3 keep exact 2^-24 bit.
    let a = Ext80 {
        sig: 0x8000_0000_0000_0000,
        exp: 0x3fff,
    };
    let b = Ext80 {
        sig: 0x8000_0100_0000_0000,
        exp: 0x3fff,
    };
    for (pc, rc, expected_sig, expected_exc, expected_c1) in [
        (3u16, 0u16, 0x8000_0080_0000_0000, 0, false),
        (2, 0, 0x8000_0080_0000_0000, 0, false),
        (0, 0, 0x8000_0000_0000_0000, EXC_PE, false),
        (0, 2, 0x8000_0100_0000_0000, EXC_PE, true),
        (0, 3, 0x8000_0000_0000_0000, EXC_PE, false),
    ] {
        let fcw = 0x007f | (pc << 8) | (rc << 10);
        let mut pending = 0;
        let (val, c1) = x87_arith::binary(0, a, b, fcw, &mut pending);
        assert_eq!(
            val,
            Ext80 {
                sig: expected_sig,
                exp: 0x4000
            },
            "pc={pc} rc={rc}"
        );
        assert_eq!(pending, expected_exc, "pc={pc} rc={rc}");
        assert_eq!(c1, expected_c1, "pc={pc} rc={rc}");
    }
}

#[test]
fn x87_sqrt_mul_div_subnormal_and_overflow_match_exact_80_bit_ieee() {
    // sqrt(2.0) across all three precision controls.
    let two = Ext80 {
        sig: 0x8000_0000_0000_0000,
        exp: 0x4000,
    };
    for (pc, expected_sig, expected_c1) in [
        (0u16, 0xb504_f300_0000_0000, false),
        (2, 0xb504_f333_f9de_6800, true),
        (3, 0xb504_f333_f9de_6484, false),
    ] {
        let mut pending = 0;
        let (val, c1) = x87_arith::sqrt(two, 0x007f | (pc << 8), &mut pending);
        assert_eq!(
            val,
            Ext80 {
                sig: expected_sig,
                exp: 0x3fff
            },
            "pc={pc}"
        );
        assert_eq!(pending, EXC_PE);
        assert_eq!(c1, expected_c1);
    }
    // sqrt(4.0) == 2.0 exact.
    let mut pending = 0;
    let (val, c1) = x87_arith::sqrt(
        Ext80 {
            sig: 0x8000_0000_0000_0000,
            exp: 0x4001,
        },
        0x037f,
        &mut pending,
    );
    assert_eq!(val, two);
    assert_eq!((pending, c1), (0, false));

    // Division: 1.0 / 3.0 in 64-bit extended precision.
    let one = Ext80 {
        sig: 0x8000_0000_0000_0000,
        exp: 0x3fff,
    };
    let three = Ext80 {
        sig: 0xc000_0000_0000_0000,
        exp: 0x4000,
    };
    pending = 0;
    let (third, c1) = x87_arith::binary(4, one, three, 0x037f, &mut pending);
    assert_eq!(
        third,
        Ext80 {
            sig: 0xaaaa_aaaa_aaaa_aaab,
            exp: 0x3ffd
        }
    );
    assert_eq!((pending, c1), (EXC_PE, true));

    // Overflow & underflow & div-by-zero & 0/0.
    let max_norm = Ext80 {
        sig: u64::MAX,
        exp: 0x7ffe,
    };
    pending = 0;
    let (ovf, _) = x87_arith::binary(3, max_norm, two, 0x037f, &mut pending);
    assert_eq!(
        ovf,
        Ext80 {
            sig: 1 << 63,
            exp: 0x7fff
        }
    );
    assert_eq!(pending, EXC_OE | EXC_PE);

    let min_sub = Ext80 { sig: 1, exp: 0 };
    pending = 0;
    let (unf, _) = x87_arith::binary(4, min_sub, two, 0x037f, &mut pending);
    assert_eq!(unf, Ext80 { sig: 0, exp: 0 });
    assert_eq!(pending, EXC_DE | EXC_UE | EXC_PE);

    pending = 0;
    let (inf, _) = x87_arith::binary(4, one, Ext80 { sig: 0, exp: 0 }, 0x037f, &mut pending);
    assert_eq!(
        inf,
        Ext80 {
            sig: 1 << 63,
            exp: 0x7fff
        }
    );
    assert_eq!(pending, EXC_ZE);

    pending = 0;
    let (nan, _) = x87_arith::binary(
        4,
        Ext80 { sig: 0, exp: 0 },
        Ext80 { sig: 0, exp: 0 },
        0x037f,
        &mut pending,
    );
    assert_eq!(nan, Ext80::QNAN);
    assert_eq!(pending, EXC_IE);
}

#[test]
fn x87_conversions_and_round_integral_cover_extremes() {
    // Subnormal f32 / f64 loads set DE and normalize into 80-bit.
    assert_eq!(
        x87_convert::from_f32_bits(1),
        (
            Ext80 {
                sig: 1 << 63,
                exp: 0x3f6a
            },
            EXC_DE
        )
    );
    assert_eq!(
        x87_convert::from_f64_bits(1),
        (
            Ext80 {
                sig: 1 << 63,
                exp: 0x3bcd
            },
            EXC_DE
        )
    );
    // INT64_MIN load is exact.
    assert_eq!(
        x87_convert::from_i64(i64::MIN),
        Ext80 {
            sig: 1 << 63,
            exp: 0xc03e
        }
    );
    // Narrow store rounding + overflow + underflow.
    let one_point_five = Ext80 {
        sig: 0xc000_0000_0000_0000,
        exp: 0x3fff,
    };
    assert_eq!(
        x87_convert::to_narrow(one_point_five, true, 0),
        (0x3fc0_0000, 0)
    );
    assert_eq!(
        x87_convert::to_narrow(one_point_five, false, 0),
        (0x3ff8_0000_0000_0000, 0)
    );
    assert_eq!(
        x87_convert::to_narrow(
            Ext80 {
                sig: 0xffff_ff80_0000_0000,
                exp: 0x407f
            },
            true,
            0
        ),
        (0x7f80_0000, EXC_OE | EXC_PE)
    );
    // Integer store rounding & overflow indefinite.
    assert_eq!(x87_convert::to_integer(one_point_five, 32, 0), (2, EXC_PE));
    assert_eq!(x87_convert::to_integer(one_point_five, 32, 3), (1, EXC_PE));
    assert_eq!(
        x87_convert::to_integer(
            Ext80 {
                sig: 1 << 63,
                exp: 0x4040
            },
            64,
            0
        ),
        (1 << 63, EXC_IE)
    );
    // FRNDINT: 1.5 nearest-even -> 2.0 (C1=1), 0.5 nearest-even -> +0.0 (C1=0).
    let mut pending = 0;
    assert_eq!(
        x87_convert::round_integral(one_point_five, 0x037f, &mut pending),
        (
            Ext80 {
                sig: 1 << 63,
                exp: 0x4000
            },
            true
        )
    );
    assert_eq!(pending, EXC_PE);
    pending = 0;
    assert_eq!(
        x87_convert::round_integral(
            Ext80 {
                sig: 1 << 63,
                exp: 0x3ffe
            },
            0x037f,
            &mut pending
        ),
        (Ext80 { sig: 0, exp: 0 }, false)
    );
    assert_eq!(pending, EXC_PE);
}

#[test]
fn x87_stack_helpers_preserve_frame_on_unmasked_fault_and_defer_memory_pop() {
    let mut frame = Frame::new(Isa::X64);
    let mut ctx = HelperContext::default();
    // Push Pi via FLDPI.
    ctx.scratch[2] = encode_load_constant(X87Constant::Pi);
    assert_eq!(x87::helper_x87_load(&mut frame, &mut ctx), 8);
    assert_eq!((frame.x87_status >> 27) & 7, 7);
    assert_eq!(read_slot(&frame, 7), (0xc90f_daa2_2168_c235, 0x4000, 0));

    // Memory FSTP does NOT pop Frame.x87_status; returns value in scratch[0..2] & final status in scratch[2].
    let status_before = frame.x87_status;
    ctx.scratch[0] = encode_store_memory(X87Width::Extended, true);
    assert_eq!(x87::helper_x87_store(&mut frame, &mut ctx), 8);
    assert_eq!(frame.x87_status, status_before);
    assert_eq!(
        (ctx.scratch[0], ctx.scratch[1]),
        (0xc90f_daa2_2168_c235, 0x4000)
    );
    assert_eq!((ctx.scratch[2] >> 27) & 7, 0);
    assert_eq!((ctx.scratch[2] >> (32 + 7 * 2)) & 3, 3);

    // Unmasked stack underflow leaves Frame.x87_status untouched and returns delta=0 with new status in scratch[0].
    let mut empty = Frame::new(Isa::X64);
    empty.x87_status &= !1; // unmask IE
    let empty_before = empty.clone();
    ctx.scratch[0] = encode_store_integer(Width::Word, true, true);
    assert_eq!(x87::helper_x87_store_integer(&mut empty, &mut ctx), 0);
    assert_eq!(empty, empty_before);
    assert_eq!(
        ctx.scratch[0] & ((1 << 16) | (1 << 22) | (1 << 25)),
        (1 << 16) | (1 << 22)
    );

    // Exercise stack load/store/sign/exchange/compare/binary/sqrt/round helpers end-to-end.
    let mut st = Frame::new(Isa::X64);
    set_slot(&mut st, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut st, 1, 0x8000_0000_0000_0000, 0x4000, 0);
    ctx.scratch[2] = encode_binary(X87Binary::Add, 1, encode_load_stack(0), true);
    assert_eq!(x87::helper_x87_binary(&mut st, &mut ctx), 8);
    assert_eq!((st.x87_status >> 27) & 7, 1);
    assert_eq!(read_slot(&st, 1), (0xc000_0000_0000_0000, 0x4000, 0));

    ctx.scratch[0] = 0; // FCHS
    assert_eq!(x87::helper_x87_sign(&mut st, &mut ctx), 8);
    assert_eq!(read_slot(&st, 1), (0xc000_0000_0000_0000, 0xc000, 0));

    ctx.scratch[0] = encode_store_stack(2, false);
    assert_eq!(x87::helper_x87_store(&mut st, &mut ctx), 8);
    ctx.scratch[0] = 2; // FXCH ST(2)
    assert_eq!(x87::helper_x87_exchange(&mut st, &mut ctx), 8);

    ctx.scratch[2] = encode_compare(2, true, true, 1);
    assert_eq!(x87::helper_x87_compare(&mut st, &mut ctx), 8);
    assert_eq!(st.flags & 0x45, 0x40); // equal -> ZF=1

    ctx.scratch[0] = 0x3f80_0000;
    ctx.scratch[2] = encode_load_memory(X87Width::Single);
    assert_eq!(x87::helper_x87_load(&mut st, &mut ctx), 8);
    ctx.scratch[0] = 42;
    ctx.scratch[2] = encode_load_integer(Width::Word);
    assert_eq!(x87::helper_x87_load(&mut st, &mut ctx), 8);
    assert_eq!(x87::helper_x87_sqrt(&mut st, &mut ctx), 8);
    assert_eq!(x87::helper_x87_round_integral(&mut st, &mut ctx), 8);
}

#[test]
fn fcomi_materializes_prior_deferred_flags_and_pseudo_zero_never_panics() {
    // Preceding 64-bit SUB 0 - 1 leaves SF=1, AF=1, CF=1 in deferred registers; FCOMI equal must
    // set ZF=1, CF=0, PF=0 while preserving SF=1 and AF=1.
    let mut frame = Frame::new(Isa::X64);
    let mut ctx = HelperContext::default();
    set_slot(&mut frame, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut frame, 1, 0x8000_0000_0000_0000, 0x3fff, 0);
    // tag: Sub (2) | Double (3 << 3) = 0x1a
    ctx.deferred = [0, 1, u64::MAX, 0x1a];
    ctx.scratch[2] = encode_compare(1, true, true, 0);
    assert_eq!(x87::helper_x87_compare(&mut frame, &mut ctx), 8);
    assert_eq!(frame.deferred, [0; 4]);
    assert_eq!(ctx.deferred, [0; 4]);
    assert_eq!(frame.flags & 0x45, 0x40); // ZF=1, PF=0, CF=0
    assert_ne!(frame.flags & (1 << 7), 0); // SF preserved from deferred SUB
    assert_ne!(frame.flags & (1 << 4), 0); // AF preserved from deferred SUB

    // Crafted 80-bit pseudo-zero (sig=0, exp=0x3fff) must classify as zero without panicking.
    let one = Ext80 {
        sig: 1 << 63,
        exp: 0x3fff,
    };
    let pseudo_zero = Ext80 {
        sig: 0,
        exp: 0x3fff,
    };
    let mut pending = 0;
    let (res, _) = x87_arith::binary(4, one, pseudo_zero, 0x037f, &mut pending);
    assert_eq!(
        res,
        Ext80 {
            sig: 1 << 63,
            exp: 0x7fff
        }
    );
    assert_eq!(pending, EXC_ZE);
}
