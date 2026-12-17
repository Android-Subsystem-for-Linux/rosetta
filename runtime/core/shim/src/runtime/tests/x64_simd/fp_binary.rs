//! Packed/scalar 四则运算、MIN/MAX 与 FP 异常。
use super::*;
use crate::ir::{VectorFpBinary, Width};

fn bits(width: Width, value: f64) -> u64 {
    match width {
        Width::Word => u64::from((value as f32).to_bits()),
        Width::Double => value.to_bits(),
        _ => unreachable!("packed FP width"),
    }
}

fn evaluate(kind: VectorFpBinary, left: f64, right: f64, width: Width) -> u64 {
    if matches!(kind, VectorFpBinary::Min | VectorFpBinary::Max) {
        let value = if left == right {
            right
        } else if matches!(kind, VectorFpBinary::Min) {
            left.min(right)
        } else {
            left.max(right)
        };
        return bits(width, value);
    }
    match width {
        Width::Word => {
            let (left, right) = (left as f32, right as f32);
            let value = match kind {
                VectorFpBinary::Add | VectorFpBinary::HorizontalAdd => left + right,
                VectorFpBinary::Sub | VectorFpBinary::HorizontalSub => left - right,
                VectorFpBinary::Mul => left * right,
                VectorFpBinary::Div => left / right,
                VectorFpBinary::AddSub => unreachable!("ADDSUB requires lane parity"),
                _ => unreachable!("evaluated FP operation"),
            };
            u64::from(value.to_bits())
        }
        Width::Double => {
            let value = match kind {
                VectorFpBinary::Add | VectorFpBinary::HorizontalAdd => left + right,
                VectorFpBinary::Sub | VectorFpBinary::HorizontalSub => left - right,
                VectorFpBinary::Mul => left * right,
                VectorFpBinary::Div => left / right,
                VectorFpBinary::AddSub => unreachable!("ADDSUB requires lane parity"),
                _ => unreachable!("evaluated FP operation"),
            };
            value.to_bits()
        }
        _ => unreachable!("packed FP width"),
    }
}

fn horizontal_pair(kind: VectorFpBinary, left: u64, right: u64, width: Width) -> u64 {
    match width {
        Width::Word => {
            let (left, right) = (f32::from_bits(left as u32), f32::from_bits(right as u32));
            let value = if kind == VectorFpBinary::HorizontalSub {
                left - right
            } else {
                left + right
            };
            u64::from(value.to_bits())
        }
        Width::Double => {
            let (left, right) = (f64::from_bits(left), f64::from_bits(right));
            if kind == VectorFpBinary::HorizontalSub {
                (left - right).to_bits()
            } else {
                (left + right).to_bits()
            }
        }
        _ => unreachable!("packed FP width"),
    }
}

fn encoding_for(kind: VectorFpBinary, width: Width, scalar: bool) -> (Option<u8>, u16) {
    let prefix = if matches!(
        kind,
        VectorFpBinary::HorizontalAdd | VectorFpBinary::HorizontalSub | VectorFpBinary::AddSub
    ) {
        Some(if width == Width::Word { 0xf2 } else { 0x66 })
    } else {
        match (width, scalar) {
            (Width::Word, false) => None,
            (Width::Double, false) => Some(0x66),
            (Width::Word, true) => Some(0xf3),
            (Width::Double, true) => Some(0xf2),
            _ => unreachable!("FP operand width"),
        }
    };
    let opcode = match kind {
        VectorFpBinary::Add => 0x58,
        VectorFpBinary::Sub => 0x5c,
        VectorFpBinary::Mul => 0x59,
        VectorFpBinary::Div => 0x5e,
        VectorFpBinary::Min => 0x5d,
        VectorFpBinary::Max => 0x5f,
        VectorFpBinary::HorizontalAdd => 0x7c,
        VectorFpBinary::HorizontalSub => 0x7d,
        VectorFpBinary::AddSub => 0xd0,
    };
    (prefix, opcode)
}

/// 同 Box64 默认（fastnan）：全部 packed/scalar FP 二元运算直接执行原生指令，
/// 不提交 MXCSR 标志、不交付未屏蔽异常，无效算术产生 A64 默认 NaN（正号）。
fn native(_kind: VectorFpBinary) -> bool {
    true
}

/// x86 的默认 QNaN 带负号；原生路径产生 A64 默认 NaN。
fn native_nan(kind: VectorFpBinary, value: u64, width: Width) -> u64 {
    let negative = if width == Width::Word {
        0xffc0_0000
    } else {
        0xfff8_0000_0000_0000
    };
    if native(kind) && value == negative {
        value & !(1 << (width.bits() - 1))
    } else {
        value
    }
}

fn check_raw_with(
    kind: VectorFpBinary,
    width: Width,
    scalar: bool,
    left: u64,
    right: u64,
    expected: u64,
    status: u64,
    fast_nan: bool,
) {
    let (prefix, opcode) = encoding_for(kind, width, scalar);
    let bytes = usize::from(width.bits() / 8);
    for memory in [false, true] {
        let mut fixture = Fixture::new(CAPACITY);
        let instruction = encoding(prefix, opcode, 3, if memory { 3 } else { 7 }, memory, false);
        let code = fixture.publish(Fixture::artifact(
            PC,
            &instruction,
            target().with_x64_fast_nan(fast_nan),
        ));
        let mut before = state(&fixture);
        for lane in 0..16 / bytes {
            before.q[3][lane * bytes..(lane + 1) * bytes]
                .copy_from_slice(&left.to_le_bytes()[..bytes]);
            before.q[7][lane * bytes..(lane + 1) * bytes]
                .copy_from_slice(&right.to_le_bytes()[..bytes]);
        }
        if memory {
            fixture.write_bytes(SLOT as usize, &before.q[7]);
        }
        let mut expected_frame = finish(&before, instruction.len());
        if !fast_nan || !native(kind) {
            expected_frame.mxcsr |= status;
        }
        let expected = if fast_nan {
            native_nan(kind, expected, width)
        } else {
            expected
        };
        if scalar {
            expected_frame.q[3][..bytes].copy_from_slice(&expected.to_le_bytes()[..bytes]);
        } else {
            for lane in 0..16 / bytes {
                let output = if matches!(
                    kind,
                    VectorFpBinary::HorizontalAdd | VectorFpBinary::HorizontalSub
                ) {
                    if lane < 16 / bytes / 2 {
                        horizontal_pair(kind, left, left, width)
                    } else {
                        horizontal_pair(kind, right, right, width)
                    }
                } else {
                    expected
                };
                expected_frame.q[3][lane * bytes..(lane + 1) * bytes]
                    .copy_from_slice(&output.to_le_bytes()[..bytes]);
            }
        }
        let mut actual = before;
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "{kind:?} fast_nan={fast_nan} scalar={scalar} memory={memory} left={left} right={right}"
        );
        actual.fpsr &= !0xbf;
        expected_frame.fpsr &= !0xbf;
        assert_eq!(
            actual, expected_frame,
            "{kind:?} fast_nan={fast_nan} scalar={scalar} left={left} right={right}"
        );
    }
}

fn check_raw(
    kind: VectorFpBinary,
    width: Width,
    scalar: bool,
    left: u64,
    right: u64,
    expected: u64,
    status: u64,
) {
    check_raw_with(kind, width, scalar, left, right, expected, status, true);
}

fn check(
    kind: VectorFpBinary,
    width: Width,
    scalar: bool,
    left: f64,
    right: f64,
    expected: u64,
    status: u64,
) {
    check_raw(
        kind,
        width,
        scalar,
        bits(width, left),
        bits(width, right),
        expected,
        status,
    );
}

fn normal(kind: VectorFpBinary, left: f64, right: f64, status: u64) {
    for width in [Width::Word, Width::Double] {
        for scalar in [false, true] {
            if matches!(
                kind,
                VectorFpBinary::HorizontalAdd
                    | VectorFpBinary::HorizontalSub
                    | VectorFpBinary::AddSub
            ) && scalar
            {
                continue;
            }
            let expected = evaluate(kind, left, right, width);
            check(kind, width, scalar, left, right, expected, status);
        }
    }
}

#[test]
fn arithmetic_results_and_status_match_independent_models() {
    normal(VectorFpBinary::Add, 1.5, 2.25, 0);
    normal(VectorFpBinary::Add, 0.1, 0.2, 0x20);
    normal(VectorFpBinary::Sub, 5.5, 2.0, 0);
    normal(VectorFpBinary::Sub, 1.0, 1e-20, 0x20);
    normal(VectorFpBinary::Mul, 1.5, 2.0, 0);
    normal(VectorFpBinary::Mul, 0.1, 0.2, 0x20);
    normal(VectorFpBinary::Div, 4.0, 2.0, 0);
    normal(VectorFpBinary::Div, 1.0, 3.0, 0x20);
    normal(VectorFpBinary::HorizontalAdd, 1.5, 2.5, 0);
    normal(VectorFpBinary::HorizontalAdd, 0.1, 0.2, 0);
    normal(VectorFpBinary::Min, 1.0, 2.0, 0);
    normal(VectorFpBinary::Max, 1.0, 2.0, 0);
}

#[test]
fn invalid_divide_overflow_and_nan_sources_have_explicit_results() {
    for width in [Width::Word, Width::Double] {
        let nan = if width == Width::Word {
            0xffc0_0000
        } else {
            0xfff8_0000_0000_0000
        };
        check(
            VectorFpBinary::Sub,
            width,
            false,
            f64::INFINITY,
            f64::INFINITY,
            nan,
            1,
        );
        check(
            VectorFpBinary::Sub,
            width,
            true,
            f64::INFINITY,
            f64::INFINITY,
            nan,
            1,
        );
        check(
            VectorFpBinary::Mul,
            width,
            false,
            0.0,
            f64::INFINITY,
            nan,
            1,
        );
        check(VectorFpBinary::Mul, width, true, 0.0, f64::INFINITY, nan, 1);
        check(VectorFpBinary::Div, width, false, 0.0, 0.0, nan, 1);
        check(VectorFpBinary::Div, width, true, 0.0, 0.0, nan, 1);
        check(
            VectorFpBinary::Div,
            width,
            false,
            1.0,
            0.0,
            bits(width, f64::INFINITY),
            4,
        );
        check(
            VectorFpBinary::Div,
            width,
            true,
            1.0,
            0.0,
            bits(width, f64::INFINITY),
            4,
        );
        let large = if width == Width::Word { 1e38 } else { 1e300 };
        check(
            VectorFpBinary::Mul,
            width,
            false,
            large,
            large,
            bits(width, f64::INFINITY),
            0x28,
        );
        check(
            VectorFpBinary::Mul,
            width,
            true,
            large,
            large,
            bits(width, f64::INFINITY),
            0x28,
        );
    }
}

#[test]
fn minmax_uses_the_second_source_for_nan_and_signed_zero() {
    for width in [Width::Word, Width::Double] {
        let (zero, negative_zero, qnan, snan) = if width == Width::Word {
            (0, 0x8000_0000, 0x7fc1_2345, 0x7f81_2345)
        } else {
            (
                0,
                0x8000_0000_0000_0000,
                0x7ff8_1234_5678_9abc,
                0x7ff0_1234_5678_9abc,
            )
        };
        check(
            VectorFpBinary::Min,
            width,
            false,
            0.0,
            -0.0,
            negative_zero,
            0,
        );
        check(
            VectorFpBinary::Max,
            width,
            false,
            0.0,
            -0.0,
            negative_zero,
            0,
        );
        check(VectorFpBinary::Min, width, false, -0.0, 0.0, zero, 0);
        check(VectorFpBinary::Max, width, false, -0.0, 0.0, zero, 0);
        check_raw(
            VectorFpBinary::Min,
            width,
            false,
            qnan,
            bits(width, 1.0),
            bits(width, 1.0),
            0,
        );
        check_raw(
            VectorFpBinary::Max,
            width,
            false,
            qnan,
            bits(width, 1.0),
            bits(width, 1.0),
            0,
        );
        check_raw(
            VectorFpBinary::Min,
            width,
            false,
            bits(width, 1.0),
            qnan,
            qnan,
            0,
        );
        check_raw(
            VectorFpBinary::Min,
            width,
            false,
            bits(width, 1.0),
            snan,
            snan,
            0,
        );
        check_raw_with(
            VectorFpBinary::Min,
            width,
            false,
            bits(width, 1.0),
            snan,
            qnan,
            1,
            false,
        );
        check_raw(
            VectorFpBinary::Max,
            width,
            false,
            snan,
            bits(width, 1.0),
            bits(width, 1.0),
            0,
        );
        check_raw_with(
            VectorFpBinary::Max,
            width,
            false,
            snan,
            bits(width, 1.0),
            bits(width, 1.0),
            1,
            false,
        );
    }
}

#[test]
fn fastnan_zero_restores_the_exact_arithmetic_path() {
    let (prefix, opcode) = encoding_for(VectorFpBinary::Mul, Width::Word, false);
    let bytes = encoding(prefix, opcode, 3, 7, false, false);
    let mut fixture = Fixture::new(CAPACITY);
    let artifact = Fixture::artifact(PC, &bytes, target().with_x64_fast_nan(false));
    let code = fixture.publish(artifact);
    let mut before = state(&fixture);
    for lane in 0..4 {
        before.q[3][lane * 4..][..4].copy_from_slice(&0.0f32.to_le_bytes());
        before.q[7][lane * 4..][..4].copy_from_slice(&f32::INFINITY.to_le_bytes());
    }
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    // x86 的无效运算产生负号 QNaN，并置 MXCSR.IE。
    for lane in 0..4 {
        assert_eq!(&actual.q[3][lane * 4..][..4], &0xffc0_0000u32.to_le_bytes());
    }
    assert_eq!(actual.mxcsr & 1, 1);
    assert_eq!(actual.pc, before.pc + bytes.len() as u64);
    assert_eq!(actual.exit, ExitKind::Fallthrough.encode(0));
}

#[test]
fn native_arithmetic_does_not_deliver_unmasked_exceptions() {
    for (kind, mask, exit, code) in [
        (
            VectorFpBinary::Div,
            0x200,
            ExitKind::X64DivideByZero,
            linux_raw_sys::general::FPE_FLTDIV as i32,
        ),
        (
            VectorFpBinary::Mul,
            0x400,
            ExitKind::X64Overflow,
            linux_raw_sys::general::FPE_FLTOVF as i32,
        ),
    ] {
        let (prefix, opcode) = encoding_for(kind, Width::Word, false);
        let mut fixture = Fixture::new(CAPACITY);
        let instruction = encoding(prefix, opcode, 3, 7, false, false);
        let executable = fixture.code(PC, &instruction);
        let mut before = state(&fixture);
        let (left, right) = if matches!(kind, VectorFpBinary::Div) {
            (1.0, 0.0)
        } else {
            (1e38, 1e38)
        };
        before.q[3][..4].copy_from_slice(&bits(Width::Word, left).to_le_bytes()[..4]);
        before.q[7][..4].copy_from_slice(&bits(Width::Word, right).to_le_bytes()[..4]);
        before.mxcsr &= !mask;
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&executable, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "{kind:?} {exit:?} {code}"
        );
        assert_eq!(actual.mxcsr, before.mxcsr);
    }
}
