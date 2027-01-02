//! x87 内联 A64 快路径（Tier 1 整数/栈/比较 + Tier 2 53 位硬件算术）的正确性、回退守卫与逐字异步原子恢复验证。
mod phase25;

use super::x64_fixture::{
    Fixture,
    boundary::TrapConfig,
    guard::{FaultCase, FaultPage},
};
use super::x87_stack::{CAPACITY, SLOT, after, execute, input, pop, push, set_slot};
use crate::{
    ir::ExitKind,
    runtime::Stop,
    state::Frame,
    target::{A64Features, Target, X64AddressWidth, X64FastRound},
};

const PC: u64 = 0x8000;

fn ext80_from_f64(value: f64) -> (u64, u64, u64) {
    let bits = value.to_bits();
    let sign = (bits >> 63) << 15;
    let exp = (bits >> 52) & 0x7ff;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    if exp == 0 && frac == 0 {
        return (0, sign, 1);
    }
    assert!(exp >= 1 && exp <= 2046, "expected normal f64: {value}");
    let sig = (1u64 << 63) | (frac << 11);
    (sig, sign | (exp + 15360), 0)
}

fn f64_from_slot(frame: &Frame, logical: usize) -> f64 {
    let phys = (((frame.x87_status >> 27) as usize) + logical) & 7;
    let raw = &frame.x87[phys];
    let sig = u64::from_le_bytes(raw[0..8].try_into().unwrap());
    let exp = u16::from_le_bytes([raw[8], raw[9]]);
    let sign = u64::from(exp >> 15) << 63;
    let biased = exp & 0x7fff;
    if biased == 0 && sig == 0 {
        return f64::from_bits(sign);
    }
    assert_eq!(sig & 0x7ff, 0, "slot not f64-exact: sig={sig:#x}");
    assert_ne!(sig >> 63, 0, "unnormal slot");
    let e64 = u64::from(biased) - 15360;
    f64::from_bits(sign | (e64 << 52) | ((sig >> 11) & 0x000f_ffff_ffff_ffff))
}

fn target_native() -> Target {
    let features = A64Features::new(false, false);
    Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
}

fn target_precise() -> Target {
    target_native().with_x64_fast_round(X64FastRound::Precise)
}

fn with_pc2(mut frame: Frame, fcw: u64) -> Frame {
    frame.x87_status = (frame.x87_status & !0xffff) | fcw;
    frame
}

#[test]
fn pc2_native_binary_ops_match_f64_across_sources_and_zero_identities() {
    let mut fixture = Fixture::new(CAPACITY);
    // 覆盖 War3 实机主线程 FCW=0x023f 与工作线程 FCW=0x027f，含 MXCSR=0x9fc0 (FTZ|DAZ)。
    for (fcw, mxcsr) in [(0x023f_u64, 0x1f80_u64), (0x027f, 0x9fc0)] {
        // 1. 寄存器二元运算（含 pop）与非精确 53 位结果：
        //    D8 F1 = FDIV st0, st1 (st0/st1); DE F9 = FDIVP st1, st0 (st1/st0); DE F1 = FDIVRP st1, st0 (st0/st1)。
        for (bytes, lhs, rhs, expected_val, pop_flag) in [
            (&[0xd8, 0xf1][..], 1.0_f64, 3.0_f64, 1.0 / 3.0, false),
            (&[0xde, 0xf9][..], 3.0_f64, 1.0_f64, 1.0 / 3.0, true),
            (&[0xde, 0xf1][..], 1.0_f64, 3.0_f64, 1.0 / 3.0, true),
            (&[0xd8, 0xc9][..], -2.5_f64, 3.25_f64, -2.5 * 3.25, false),
            (&[0xde, 0xc9][..], 0.0_f64, -5.0_f64, -0.0_f64, true),
            (&[0xd8, 0xe1][..], 1.75_f64, 1.75_f64, 0.0_f64, false),
            (&[0xd8, 0xc1][..], -0.0_f64, -0.0_f64, -0.0_f64, false),
            (&[0xd8, 0xc1][..], 2.5_f64, -2.5_f64, 0.0_f64, false),
        ] {
            let mut before = with_pc2(input(&fixture), fcw);
            before.mxcsr = mxcsr;
            let (l_sig, l_exp, l_tag) = ext80_from_f64(lhs);
            let (r_sig, r_exp, r_tag) = ext80_from_f64(rhs);
            set_slot(&mut before, 0, l_sig, l_exp, l_tag);
            set_slot(&mut before, 1, r_sig, r_exp, r_tag);
            let actual = execute(&mut fixture, bytes, &before);
            let got = f64_from_slot(&actual, 0);
            assert_eq!(
                got.to_bits(),
                expected_val.to_bits(),
                "fcw={fcw:#x} mxcsr={mxcsr:#x} bytes={bytes:02x?}"
            );
            // 确证走硬件快路径而非静默回退 Helper（1.0/3.0 在快路径不置 FSW.PE）。
            assert_eq!(actual.x87_status & (0x20 << 16), 0);
            let expected_top = if pop_flag { 1 } else { 0 };
            assert_eq!((actual.x87_status >> 27) & 7, expected_top);
        }

        // 2. 内存源（m32 / m64 / m16int / m32int）。
        fixture.write_bytes(SLOT as usize, &1.5_f32.to_bits().to_le_bytes());
        let mut before = with_pc2(input(&fixture), fcw);
        before.mxcsr = mxcsr;
        let (s, e, t) = ext80_from_f64(7.0);
        set_slot(&mut before, 0, s, e, t);
        let actual = execute(&mut fixture, &[0xd8, 0x0b], &before); // FMUL dword [rbx]
        assert_eq!(f64_from_slot(&actual, 0).to_bits(), 10.5_f64.to_bits());

        fixture.write_bytes(SLOT as usize, &0.125_f64.to_bits().to_le_bytes());
        let actual = execute(&mut fixture, &[0xdc, 0x03], &before); // FADD qword [rbx]
        assert_eq!(f64_from_slot(&actual, 0).to_bits(), 7.125_f64.to_bits());

        fixture.write_bytes(SLOT as usize, &(-3_i16).to_le_bytes());
        let actual = execute(&mut fixture, &[0xde, 0x0b], &before); // FIMUL word [rbx]
        assert_eq!(f64_from_slot(&actual, 0).to_bits(), (-21.0_f64).to_bits());

        fixture.write_bytes(SLOT as usize, &4_i32.to_le_bytes());
        let actual = execute(&mut fixture, &[0xda, 0x33], &before); // FIDIV dword [rbx]
        assert_eq!(f64_from_slot(&actual, 0).to_bits(), 1.75_f64.to_bits());
    }
}

#[test]
fn pc2_boundary_cases_fall_back_to_exact_80bit_helper() {
    let mut fixture = Fixture::new(CAPACITY);

    // 1. MXCSR=0x9FC0 (FPCR.FZ=1) 下次正规差值必须回退精确 80 位，绝不误冲刷成 0.0。
    let mut before = with_pc2(input(&fixture), 0x027f);
    before.mxcsr = 0x9fc0;
    let a = f64::from_bits((1u64 << 52) | (1u64 << 4)); // 2^-1022 + 2^-1070
    let b = f64::from_bits(1u64 << 52); // 2^-1022
    let (a_sig, a_exp, a_tag) = ext80_from_f64(a);
    let (b_sig, b_exp, b_tag) = ext80_from_f64(b);
    set_slot(&mut before, 0, a_sig, a_exp, a_tag);
    set_slot(&mut before, 1, b_sig, b_exp, b_tag);
    let actual = execute(&mut fixture, &[0xd8, 0xe1], &before); // FSUB st0, st1
    let mut expected = after(&before, 2);
    set_slot(&mut expected, 0, 0x8000_0000_0000_0000, 16383 - 1070, 0);
    assert_eq!(actual.x87, expected.x87);
    assert_eq!(actual.x87_status, expected.x87_status);

    // 2. 2^-600 * 2^-600（f64 下溢为 0，但 80 位正常）与 2^600 * 2^600（f64 溢出为 Inf，但 80 位正常）。
    for (exp_in, exp_out) in [(16383 - 600, 16383 - 1200), (16383 + 600, 16383 + 1200)] {
        let mut before = with_pc2(input(&fixture), 0x023f);
        set_slot(&mut before, 0, 0x8000_0000_0000_0000, exp_in, 0);
        set_slot(&mut before, 1, 0x8000_0000_0000_0000, exp_in, 0);
        let actual = execute(&mut fixture, &[0xd8, 0xc9], &before); // FMUL st0, st1
        let mut expected = after(&before, 2);
        set_slot(&mut expected, 0, 0x8000_0000_0000_0000, exp_out, 0);
        assert_eq!(actual.x87, expected.x87);
        assert_eq!(actual.x87_status, expected.x87_status);
    }

    // 3. MXCSR 处于非 RN 舍入（RC=3 RZ = 0x7f80）时必须回退以遵守 FCW 的 RN-even。
    let mut before = with_pc2(input(&fixture), 0x023f);
    before.mxcsr = 0x7f80;
    let (l_sig, l_exp, l_tag) = ext80_from_f64(1.0);
    let (r_sig, r_exp, r_tag) = ext80_from_f64(3.0);
    set_slot(&mut before, 0, l_sig, l_exp, l_tag);
    set_slot(&mut before, 1, r_sig, r_exp, r_tag);
    let actual = execute(&mut fixture, &[0xd8, 0xf1], &before);
    assert_eq!(
        f64_from_slot(&actual, 0).to_bits(),
        (1.0_f64 / 3.0).to_bits()
    );
    assert_ne!(actual.x87_status & (0x20 << 16), 0);

    // 4. Precise 模式始终走精确 Helper，精确设置 PE 与 C1。
    let mut before = with_pc2(input(&fixture), 0x023f);
    set_slot(&mut before, 0, l_sig, l_exp, l_tag);
    set_slot(&mut before, 1, r_sig, r_exp, r_tag);
    let code = fixture.publish(Fixture::artifact(PC, &[0xd8, 0xf1], target_precise()));
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_ne!(actual.x87_status & (0x20 << 16), 0);
}

#[test]
fn inline_ftol2_ffree_step_top_and_fcomi_deferred_match_exact_semantics() {
    let mut fixture = Fixture::new(CAPACITY);

    // 1. FFREE ST(1) (DD C1)、FINCSTP (D9 F7)、FDECSTP (D9 F6)。
    let mut before = input(&fixture);
    set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
    set_slot(&mut before, 1, 0xc000_0000_0000_0000, 0x3fff, 0);
    let actual = execute(&mut fixture, &[0xdd, 0xc1], &before);
    let mut expected = after(&before, 2);
    expected.x87_status |= 3u64 << 34;
    assert_eq!(actual, expected);

    let mut before_c1 = before.clone();
    before_c1.x87_status |= 1 << 25; // C1=1，FINCSTP/FDECSTP 必须清零 C1
    let actual = execute(&mut fixture, &[0xd9, 0xf7], &before_c1);
    let mut expected = after(&before_c1, 2);
    expected.x87_status = (expected.x87_status & !(0x3800_0000 | (1 << 25))) | (1 << 27);
    assert_eq!(actual, expected);

    let actual = execute(&mut fixture, &[0xd9, 0xf6], &before_c1);
    let mut expected = after(&before_c1, 2);
    expected.x87_status = (expected.x87_status & !(0x3800_0000 | (1 << 25))) | (7 << 27);
    assert_eq!(actual, expected);

    // 2. MSVC _ftol2 模式（FCW=0x0e7f RC=3 RZ 截断 + FISTP m64）。
    for (val, want) in [(3.9_f64, 3_i64), (-3.9_f64, -3_i64), (-0.75_f64, 0_i64)] {
        let mut before = with_pc2(input(&fixture), 0x0e7f);
        let (s, e, t) = ext80_from_f64(val);
        set_slot(&mut before, 0, s, e, t);
        let actual = execute(&mut fixture, &[0xdf, 0x3b], &before);
        assert_eq!(fixture.read(SLOT) as i64, want);
        assert_ne!(actual.x87_status & (0x20 << 16), 0);
        assert_eq!((actual.x87_status >> 27) & 7, 1);
    }

    // 3. FCOMI 紧跟算术指令（x22 延迟标志非零）须保留 SF/OF/AF。
    let mut before = input(&fixture);
    before.gpr[0] = 0;
    set_slot(&mut before, 0, 0xc000_0000_0000_0000, 0x3fff, 0); // 1.5
    set_slot(&mut before, 1, 0x8000_0000_0000_0000, 0x3fff, 0); // 1.0
    // sub eax, 1 (SF=1, AF=1, CF=1, PF=1) ; fcomip st0, st1 (1.5 > 1.0 => CF=0, PF=0, ZF=0, 保留 SF/AF)
    let actual = execute(&mut fixture, &[0x83, 0xe8, 0x01, 0xdf, 0xf1], &before);
    assert_eq!(actual.flags & 0x45, 0);
    assert_ne!(actual.flags & 0x80, 0, "SF must be preserved");
    assert_ne!(actual.flags & 0x10, 0, "AF must be preserved");
    assert_eq!((actual.x87_status >> 27) & 7, 1);
}

#[test]
fn every_trap_word_preserves_strict_x87_atomicity() {
    let target = target_native();
    let mut fixture = Fixture::new(CAPACITY);

    // 1. FLD m32 (WriteSlot on push)
    let artifact = Fixture::artifact(PC, &[0xd9, 0x03], target);
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("fld-m32"),
        |fixture| {
            fixture.write_bytes(SLOT as usize, &1.5_f32.to_bits().to_le_bytes());
            let before = input(fixture);
            let mut expected = after(&before, 2);
            push(&mut expected, 0xc000_0000_0000_0000, 0x3fff, 0);
            (before.clone(), (before, expected))
        },
        |_, offset, actual, (before, expected)| {
            assert!(
                actual == before || actual == expected,
                "fld-m32 partial state at offset={offset}"
            );
        },
        |_, _, actual, (_, expected)| assert_eq!(actual, expected),
    );

    // 2. FADDP ST(1), ST(0) under FCW=0x023f (Tier 2 WriteSlot + pop)
    let artifact = Fixture::artifact(PC, &[0xde, 0xc1], target);
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("faddp-pc2"),
        |fixture| {
            let mut before = with_pc2(input(fixture), 0x023f);
            let (l_sig, l_exp, l_tag) = ext80_from_f64(1.5);
            let (r_sig, r_exp, r_tag) = ext80_from_f64(2.25);
            set_slot(&mut before, 0, l_sig, l_exp, l_tag);
            set_slot(&mut before, 1, r_sig, r_exp, r_tag);
            let mut expected = after(&before, 2);
            let (sum_sig, sum_exp, sum_tag) = ext80_from_f64(3.75);
            set_slot(&mut expected, 1, sum_sig, sum_exp, sum_tag);
            pop(&mut expected);
            (before.clone(), (before, expected))
        },
        |_, offset, actual, (before, expected)| {
            assert!(
                actual == before || actual == expected,
                "faddp-pc2 partial state at offset={offset}"
            );
        },
        |_, _, actual, (_, expected)| assert_eq!(actual, expected),
    );

    // 3. FXCH ST(1) (SwapSlots)
    let artifact = Fixture::artifact(PC, &[0xd9, 0xc9], target);
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("fxch-st1"),
        |fixture| {
            let mut before = input(fixture);
            set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
            set_slot(&mut before, 1, 0, 0, 1);
            let mut expected = after(&before, 2);
            set_slot(&mut expected, 0, 0, 0, 1);
            set_slot(&mut expected, 1, 0x8000_0000_0000_0000, 0x3fff, 0);
            (before.clone(), (before, expected))
        },
        |_, offset, actual, (before, expected)| {
            assert!(
                actual == before || actual == expected,
                "fxch-st1 partial state at offset={offset}"
            );
        },
        |_, _, actual, (_, expected)| assert_eq!(actual, expected),
    );

    // 4. FSTP ST(1) (WriteSlot + pop)
    let artifact = Fixture::artifact(PC, &[0xdd, 0xd9], target);
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("fstp-st1"),
        |fixture| {
            let mut before = input(fixture);
            set_slot(&mut before, 0, 0xc000_0000_0000_0000, 0x3fff, 0);
            set_slot(&mut before, 1, 0, 0, 1);
            let mut expected = after(&before, 2);
            set_slot(&mut expected, 1, 0xc000_0000_0000_0000, 0x3fff, 0);
            pop(&mut expected);
            (before.clone(), (before, expected))
        },
        |_, offset, actual, (before, expected)| {
            assert!(
                actual == before || actual == expected,
                "fstp-st1 partial state at offset={offset}"
            );
        },
        |_, _, actual, (_, expected)| assert_eq!(actual, expected),
    );

    // 5. FCOMIP ST(0), ST(1) (FlagsAndStatus + pop)
    let artifact = Fixture::artifact(PC, &[0xdf, 0xf1], target);
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("fcomip-st1"),
        |fixture| {
            let mut before = input(fixture);
            set_slot(&mut before, 0, 0x8000_0000_0000_0000, 0x3fff, 0);
            set_slot(&mut before, 1, 0xc000_0000_0000_0000, 0x3fff, 0);
            let mut expected = after(&before, 2);
            expected.flags = (before.flags & !0x45) | 1;
            expected.deferred = [0; 4];
            pop(&mut expected);
            (before.clone(), (before, expected))
        },
        |_, offset, actual, (before, expected)| {
            assert!(
                actual == before || actual == expected,
                "fcomip-st1 partial state at offset={offset}"
            );
        },
        |_, _, actual, (_, expected)| assert_eq!(actual, expected),
    );
}

#[test]
fn x87_cached_run_butterfly_interleaved_int_and_f32_subnormal() {
    // 模仿 Mp3dec.asi IMDCT 蝶形序列：含穿插整数指令、FXCH、FCHS、FSTP m32 与剩余脏槽刷回。
    let bytes: &[u8] = &[
        0xd9, 0x43, 0x04, // fld dword [rbx + 4]   (b = -1.25)
        0xd9, 0x03, // fld dword [rbx]             (a = 2.5)
        0xd9, 0x43, 0x08, // fld dword [rbx + 8]   (c = 3.0)
        0xd8, 0xc9, // fmul st0, st1               (c * a = 7.5)
        0xd9, 0x43, 0x0c, // fld dword [rbx + 12]  (d = 0.5)
        0xd8, 0xcb, // fmul st0, st3               (d * b = -0.625)
        0xde, 0xe9, // fsubp st1, st0              (7.5 - (-0.625) = 8.125)
        0xd9, 0x5b, 0x10, // fstp dword [rbx + 16]
        0x83, 0xc0, 0x07, // add eax, 7            (interleaved int)
        0xd9, 0xc9, // fxch st1                    (st0 = b, st1 = a)
        0xd9, 0xe0, // fchs                        (st0 = -b = 1.25)
        0xde, 0xc1, // faddp st1, st0              (a - b = 3.75)
        0xd9, 0x5b, 0x14, // fstp dword [rbx + 20]
        0xd9, 0xe8, // fld1
        0xd8, 0xc0, // fadd st0, st0               (leave dirty ST(0) = 2.0)
    ];
    let native_art = Fixture::artifact(PC, bytes, target_native());
    let precise_art = Fixture::artifact(PC, bytes, target_precise());
    let end_pc = PC + bytes.len() as u64;
    let hot_span = |art: &crate::backend::Artifact| {
        art.state_points()
            .iter()
            .find(|p| {
                matches!(
                    p.pc,
                    crate::recovery::Pc::Guest(pc) | crate::recovery::Pc::TargetConstant(pc)
                        if pc == end_pc
                )
            })
            .expect("hot end checkpoint")
            .end
    };
    let hot_end = hot_span(&native_art);
    let precise_hot_end = hot_span(&precise_art);
    assert!(
        hot_end * 3 < precise_hot_end,
        "cached hot run should be >3x smaller than uncached: hot={hot_end} precise_hot={precise_hot_end}"
    );

    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.publish(native_art);
    for (fcw, mxcsr) in [(0x023f_u64, 0x1f80_u64), (0x027f, 0x9fc0)] {
        for (idx, val) in [2.5_f32, -1.25, 3.0, 0.5].into_iter().enumerate() {
            fixture.write_bytes(SLOT as usize + idx * 4, &val.to_bits().to_le_bytes());
        }
        let mut state = with_pc2(input(&fixture), fcw);
        state.mxcsr = mxcsr;
        state.gpr[0] = 10;
        assert_eq!(
            fixture.execute(&code, &mut state),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[0], 17);
        assert_eq!(
            f32::from_bits(fixture.read(SLOT + 16) as u32).to_bits(),
            8.125_f32.to_bits()
        );
        assert_eq!(
            f32::from_bits(fixture.read(SLOT + 20) as u32).to_bits(),
            3.75_f32.to_bits()
        );
        assert_eq!((state.x87_status >> 27) & 7, 7);
        assert_eq!(f64_from_slot(&state, 0).to_bits(), 2.0_f64.to_bits());
    }

    // f32 次正规输入（MXCSR=0x1f80 FZ=0）经硬件 fcvt 精确转为正常 f64，无回退丢失。
    let sub_f32 = f32::from_bits(1);
    fixture.write_bytes(SLOT as usize, &sub_f32.to_bits().to_le_bytes());
    let state = with_pc2(input(&fixture), 0x027f);
    let sub_bytes = &[0xd9, 0x03, 0xd8, 0xc0, 0xd9, 0x5b, 0x04]; // fld [rbx]; fadd st0,st0; fstp [rbx+4]
    let actual = execute(&mut fixture, sub_bytes, &state);
    assert_eq!(
        f32::from_bits(fixture.read(SLOT + 4) as u32).to_bits(),
        (sub_f32 + sub_f32).to_bits()
    );
    assert_eq!((actual.x87_status >> 32) & 0xffff, 0xffff);
}

#[test]
fn x87_cached_run_slow_fallbacks_preserve_exact_80bit_semantics() {
    let mut fixture = Fixture::new(CAPACITY);
    // fld1; fld qword [rbx]; fdivp st1, st0 (1.0 / 3.0)
    let bytes = &[0xd9, 0xe8, 0xdd, 0x03, 0xde, 0xf9];
    fixture.write_bytes(SLOT as usize, &3.0_f64.to_bits().to_le_bytes());

    // 1. FCW=0x037f (PC=3, 64-bit) 必须走冷运行体，保留 64 位尾数低 11 位。
    let before = with_pc2(input(&fixture), 0x037f);
    let actual = execute(&mut fixture, bytes, &before);
    let phys = ((actual.x87_status >> 27) & 7) as usize;
    let sig = u64::from_le_bytes(actual.x87[phys][..8].try_into().unwrap());
    assert_ne!(sig & 0x7ff, 0, "PC=3 slow run must retain 64-bit mantissa");

    // 2. FCW=0x007f (PC=0, 24-bit) 命中缓存段 `fcvt s` 路径并按 24 位舍入。
    let before = with_pc2(input(&fixture), 0x007f);
    let actual = execute(&mut fixture, bytes, &before);
    let phys = ((actual.x87_status >> 27) & 7) as usize;
    let sig = u64::from_le_bytes(actual.x87[phys][..8].try_into().unwrap());
    assert_eq!(sig & 0x0000_00ff_ffff_ffff, 0, "PC=0 must round to 24 bits");

    // 3. MXCSR=0x7f80 (RC=3 RZ) 必须走冷运行体以遵守 FCW RN-even 并置 FSW.PE。
    let mut before = with_pc2(input(&fixture), 0x023f);
    before.mxcsr = 0x7f80;
    let actual = execute(&mut fixture, bytes, &before);
    assert_ne!(actual.x87_status & (0x20 << 16), 0);
    assert_eq!(
        f64_from_slot(&actual, 0).to_bits(),
        (1.0_f64 / 3.0).to_bits()
    );

    // 4. 入口预置槽含真 64 位尾数低位非零时必须走冷运行体，无损保留低位。
    let mut before = with_pc2(input(&fixture), 0x027f);
    set_slot(&mut before, 0, 0x8000_0000_0000_0001, 0x3fff, 0);
    let actual = execute(&mut fixture, &[0xd9, 0xe8, 0xd9, 0xc9], &before);
    let phys = ((actual.x87_status >> 27) & 7) as usize;
    assert_eq!(
        u64::from_le_bytes(actual.x87[phys][..8].try_into().unwrap()),
        0x8000_0000_0000_0001
    );

    // 5. 空栈下溢必须走冷运行体并置 FSW.IE | FSW.SF。
    let before = with_pc2(input(&fixture), 0x027f);
    let actual = execute(&mut fixture, &[0xd8, 0xc1, 0xdd, 0xd8], &before);
    assert_eq!((actual.x87_status >> 16) & 0x41, 0x41);
}

#[test]
fn x87_cached_run_mid_run_page_fault_recovers_cached_slots() {
    let page = rustix::param::page_size();
    let fault_slot = (SLOT as usize + page).next_multiple_of(page);
    let mut fixture = Fixture::new(CAPACITY);
    let bytes: &[u8] = &[
        0xd9, 0x03, // PC+0: fld dword [rbx]  (succeeds -> cached in d27)
        0xd9, 0x02, // PC+2: fld dword [rdx]  (SIGSEGV on guarded page!)
        0xde, 0xc1, // PC+4: faddp st1, st0
        0xd9, 0x5b, 0x04, // PC+6: fstp dword [rbx + 4]
    ];
    let code = fixture.publish(Fixture::artifact(PC, bytes, target_native()));
    let case = FaultCase::load(fault_slot, 4, FaultPage::NoAccess, "x87-cached-mid-fld");
    let (_, _, mut state, _) = fixture.run_guarded_fault(&code, case, |fixture| {
        fixture.write_bytes(SLOT as usize, &2.5_f32.to_bits().to_le_bytes());
        let mut state = with_pc2(input(fixture), 0x027f);
        state.gpr[2] = fault_slot as u64;
        (state, fixture.bytes())
    });
    assert_eq!(state.pc, PC + 2, "must stop at faulting second FLD");
    assert_eq!(
        (state.x87_status >> 27) & 7,
        7,
        "first FLD push must be materialized"
    );
    assert_eq!(f64_from_slot(&state, 0).to_bits(), 2.5_f64.to_bits());

    // 权限已恢复，写入 1.25_f32 后从故障 PC+2 重试，验证完整算术提交。
    fixture.write_bytes(fault_slot, &1.25_f32.to_bits().to_le_bytes());
    let retry_code = fixture.publish(Fixture::artifact(PC + 2, &bytes[2..], target_native()));
    assert_eq!(
        fixture.execute(&retry_code, &mut state),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        f32::from_bits(fixture.read(SLOT + 4) as u32).to_bits(),
        3.75_f32.to_bits()
    );
    assert_eq!((state.x87_status >> 32) & 0xffff, 0xffff);
}

#[test]
fn x87_cached_run_every_trap_word_recovers_exact_boundary() {
    let bytes: &[u8] = &[
        0xd9, 0x03, // +0: fld dword [rbx]        -> ST0=2.0, ST1=4.0
        0xd9, 0xc9, // +2: fxch st1               -> ST0=4.0, ST1=2.0
        0x83, 0xc0, 0x05, // +4: add eax, 5       -> eax=15
        0xd8, 0xc9, // +7: fmul st0, st1          -> ST0=8.0, ST1=2.0 (clears C1)
        0xd9, 0x5b, 0x04, // +9: fstp dword [rbx+4] -> writes 8.0, ST0=2.0
        0xd9, 0xe0, // +12: fchs                  -> ST0=-2.0
    ];
    let artifact = Fixture::artifact(PC, bytes, target_native());
    let mut fixture = Fixture::new(CAPACITY);
    let offsets = [0u64, 2, 4, 7, 9, 12, 14];
    fixture.for_each_trap_word(
        &artifact,
        TrapConfig::new("x87-cached-run"),
        |fixture| {
            fixture.write_bytes(SLOT as usize, &2.0_f32.to_bits().to_le_bytes());
            fixture.write_bytes(SLOT as usize + 4, &0u32.to_le_bytes());
            let mut s0 = with_pc2(input(fixture), 0x027f);
            s0.x87_status |= 1 << 25; // C1=1 before FMUL
            s0.gpr[0] = 10;
            let (sig4, exp4, tag4) = ext80_from_f64(4.0);
            set_slot(&mut s0, 0, sig4, exp4, tag4);
            let mut states = vec![s0.clone()];
            // 逐条执行参考语义（以 Precise 模式单步获取每条边界精确状态，排除缓存段自身）。
            let precise = target_precise();
            let mut cur = s0.clone();
            for win in offsets.windows(2) {
                let step_art = Fixture::artifact(
                    PC + win[0],
                    &bytes[win[0] as usize..win[1] as usize],
                    precise,
                );
                let step_code = fixture.publish(step_art);
                assert_eq!(
                    fixture.execute(&step_code, &mut cur),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                cur.x87_status &= !(0x20 << 16);
                states.push(cur.clone());
            }
            // 重置输出槽供单步陷阱执行。
            fixture.write_bytes(SLOT as usize + 4, &0u32.to_le_bytes());
            (s0, states)
        },
        |_, offset, actual, states| {
            let idx = offsets
                .iter()
                .position(|&off| PC + off == actual.pc)
                .unwrap_or_else(|| panic!("unexpected pc={:#x} at offset={offset}", actual.pc));
            let mut want = states[idx].clone();
            // 缓存段未写被弹出空槽的 Frame.x87 历史字节；仅比较规范状态字与非空槽及 GPR/flags。
            let mut got = actual.clone();
            for phys in 0..8usize {
                if ((want.x87_status >> (32 + phys * 2)) & 3) == 3 {
                    want.x87[phys] = [0; 16];
                    got.x87[phys] = [0; 16];
                }
            }
            assert_eq!(
                got, want,
                "cached-run mismatch at offset={offset} idx={idx}"
            );
        },
        |_, _, actual, states| {
            let mut want = states.last().unwrap().clone();
            let mut got = actual.clone();
            for phys in 0..8usize {
                if ((want.x87_status >> (32 + phys * 2)) & 3) == 3 {
                    want.x87[phys] = [0; 16];
                    got.x87[phys] = [0; 16];
                }
            }
            assert_eq!(got, want);
        },
    );
}
