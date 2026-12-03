//! MINSS/MINSD/MAXSS/MAXSD 的第二源选择、NaN 和精确提交。
use super::*;
use crate::ir::Width;

fn nan(bits: u64, width: Width) -> Option<bool> {
    match width {
        Width::Word => {
            let bits = bits as u32;
            let nan = bits & 0x7f80_0000 == 0x7f80_0000 && bits & 0x007f_ffff != 0;
            nan.then_some(bits & 0x0040_0000 == 0)
        }
        Width::Double => {
            let nan = bits & 0x7ff0_0000_0000_0000 == 0x7ff0_0000_0000_0000
                && bits & 0x000f_ffff_ffff_ffff != 0;
            nan.then_some(bits & 0x0008_0000_0000_0000 == 0)
        }
        _ => unreachable!("scalar MIN/MAX width"),
    }
}

fn numeric(bits: u64, width: Width) -> f64 {
    match width {
        Width::Word => f64::from(f32::from_bits(bits as u32)),
        Width::Double => f64::from_bits(bits),
        _ => unreachable!("scalar MIN/MAX width"),
    }
}

fn expected(before: &Frame, left: u64, right: u64, minimum: bool, width: Width) -> Frame {
    let mut after = finish(before, 4);
    let left_nan = nan(left, width);
    let right_nan = nan(right, width);
    let choose_right = if left_nan.is_some() || right_nan.is_some() {
        true
    } else {
        let left_value = numeric(left, width);
        let right_value = numeric(right, width);
        left_value == right_value
            || if minimum {
                left_value > right_value
            } else {
                left_value < right_value
            }
    };
    let mut result = if choose_right { right } else { left };
    if choose_right && right_nan == Some(true) {
        result |= if width == Width::Word {
            0x0040_0000
        } else {
            0x0008_0000_0000_0000
        };
    }
    let bytes = usize::from(width.bits() / 8);
    after.q[3][..bytes].copy_from_slice(&result.to_le_bytes()[..bytes]);
    if left_nan == Some(true) || right_nan == Some(true) {
        after.mxcsr |= 1;
    }
    after
}

fn values(double: bool) -> [(u64, u64); 13] {
    let (zero, negative_zero, one, two, inf, qnan, snan) = if double {
        (
            0,
            0x8000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0x7ff8_1234_5678_9abc,
            0x7ff0_1234_5678_9abc,
        )
    } else {
        (
            0,
            0x8000_0000,
            0x3f80_0000,
            0x4000_0000,
            0x7f80_0000,
            0x7fc1_2345,
            0x7f81_2345,
        )
    };
    [
        (one, two),
        (two, one),
        (one, one),
        (zero, negative_zero),
        (negative_zero, zero),
        (qnan, one),
        (one, qnan),
        (snan, one),
        (one, snan),
        (snan, qnan),
        (qnan, snan),
        (inf, zero),
        (zero, inf),
    ]
}

fn instruction(minimum: bool, double: bool, memory: bool) -> Vec<u8> {
    encoding(
        Some(if double { 0xf2 } else { 0xf3 }),
        if minimum { 0x5d } else { 0x5f },
        3,
        if memory { 3 } else { 7 },
        memory,
        false,
    )
}

#[test]
fn minmax_selects_the_second_source_for_nan_equality_and_signed_zero() {
    for double in [false, true] {
        let width = if double { Width::Double } else { Width::Word };
        let bytes = usize::from(width.bits() / 8);
        for minimum in [true, false] {
            for memory in [false, true] {
                let mut fixture = Fixture::new(CAPACITY);
                let code = fixture.code(PC, &instruction(minimum, double, memory));
                for (left, right) in values(double) {
                    fixture.write_bytes(SLOT as usize, &right.to_le_bytes()[..bytes]);
                    let mut before = state(&fixture);
                    before.q[3][..bytes].copy_from_slice(&left.to_le_bytes()[..bytes]);
                    before.q[7][..bytes].copy_from_slice(&right.to_le_bytes()[..bytes]);
                    let expected = expected(&before, left, right, minimum, width);
                    let mut actual = before;
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "left={left:#x} right={right:#x} minimum={minimum} memory={memory}"
                    );
                    assert_eq!(actual, expected, "left={left:#x} right={right:#x}");
                }
            }
        }
    }
}

#[test]
fn unmasked_either_source_snan_faults_before_the_result_commits() {
    for (left, right) in [
        (0x7f81_2345_u64, 0x3f80_0000_u64),
        (0x3f80_0000_u64, 0x7f81_2345_u64),
    ] {
        for memory in [false, true] {
            let mut fixture = Fixture::new(CAPACITY);
            let instruction = instruction(true, false, memory);
            let code = fixture.code(PC, &instruction);
            fixture.write_bytes(SLOT as usize, &right.to_le_bytes()[..4]);
            let mut before = state(&fixture);
            before.q[3][..4].copy_from_slice(&left.to_le_bytes()[..4]);
            before.q[7][..4].copy_from_slice(&right.to_le_bytes()[..4]);
            before.mxcsr &= !0x80;
            let mut actual = before.clone();
            let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
                panic!("unmasked SNaN did not fault")
            };
            assert_eq!(
                (fault.signal(), fault.code(), fault.address()),
                (libc::SIGFPE, linux_raw_sys::general::FPE_FLTINV as i32, PC)
            );
            let mut expected = before;
            expected.exit = ExitKind::X64InvalidOperation.encode(4);
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn minmax_memory_faults_and_commit_points_are_exact() {
    let (left, right) = (0x3f80_0000_u64, 0x7f81_2345_u64);
    let instruction = instruction(true, false, true);
    let mut fixture = Fixture::new(CAPACITY);
    let artifact = Fixture::artifact(PC, &instruction, target());
    let point = artifact
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    fixture.write_bytes(SLOT as usize, &right.to_le_bytes()[..4]);
    for (offset, after) in [(point.start, false), (point.end, true)] {
        let code = fixture.publish(artifact.with_trap(offset as usize));
        let mut before = state(&fixture);
        before.q[3][..4].copy_from_slice(&left.to_le_bytes()[..4]);
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("trap did not fire at {offset}")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        if after {
            assert_eq!(actual, expected(&before, left, right, true, Width::Word));
        } else {
            assert_eq!(actual, before);
        }
    }

    let code = fixture.code(PC, &instruction);
    let mut before = state(&fixture);
    before.gpr[3] = CAPACITY as u64 - 2;
    let mut actual = before.clone();
    let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
        panic!("out-of-window MIN/MAX did not fault")
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(actual, before);
}

/// SNaN 走产物末尾的冷路径，有序输入只走热路径；两条路径的每个原生字被打断后
/// 都恢复为指令前或指令完成。
#[test]
fn self_minmax_traps_resume_exactly_on_the_hot_and_nan_paths() {
    let instruction = encoding(Some(0xf3), 0x5d, 3, 3, false, false);
    let artifact = Fixture::artifact(PC, &instruction, target());
    for (input, offset) in [0x7f81_2345_u64, 0x3f80_0000]
        .into_iter()
        .flat_map(|input| {
            (0..artifact.code().len())
                .step_by(4)
                .map(move |offset| (input, offset))
        })
    {
        let mut fixture = Fixture::new(CAPACITY);
        let mut before = state(&fixture);
        before.q[3][..4].copy_from_slice(&input.to_le_bytes()[..4]);
        let after = expected(&before, input, input, true, Width::Word);
        let code = fixture.publish(artifact.with_trap(offset));
        let mut actual = before.clone();
        match fixture.execute(&code, &mut actual) {
            Stop::Fault(fault) => {
                assert_eq!(
                    fault.signal(),
                    libc::SIGTRAP,
                    "input={input:#x} offset={offset}"
                );
                if actual.pc == before.pc {
                    assert_eq!(actual, before, "offset={offset}");
                } else {
                    assert_eq!(actual, after, "offset={offset}");
                }
            }
            Stop::Boundary(ExitKind::Fallthrough) => assert_eq!(actual, after),
            other => panic!("offset={offset}: {other:?}"),
        }
    }
}
