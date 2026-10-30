//! DPPS 的固定归约、双立即数掩码、NaN 和 MXCSR 精确提交。
use super::*;

fn vector(lanes: [u32; 4]) -> [u8; 16] {
    core::array::from_fn(|index| lanes[index / 4].to_le_bytes()[index % 4])
}

fn model(left: [u32; 4], right: [u32; 4], control: u8) -> ([u32; 4], u64) {
    let mut products = [0.0_f32; 4];
    let mut status = 0;
    for lane in 0..4 {
        if control & (0x10 << lane) == 0 {
            continue;
        }
        let (a, b) = (f32::from_bits(left[lane]), f32::from_bits(right[lane]));
        products[lane] = a * b;
        if f64::from(products[lane]) != f64::from(a) * f64::from(b) {
            status |= 0x20;
        }
    }
    let first = products[0] + products[1];
    let second = products[2] + products[3];
    if f64::from(first) != f64::from(products[0]) + f64::from(products[1])
        || f64::from(second) != f64::from(products[2]) + f64::from(products[3])
    {
        status |= 0x20;
    }
    let dot = first + second;
    if f64::from(dot) != f64::from(first) + f64::from(second) {
        status |= 0x20;
    }
    (
        core::array::from_fn(|lane| {
            if control & (1 << lane) != 0 {
                dot.to_bits()
            } else {
                0
            }
        }),
        status,
    )
}

fn expected(before: &Frame, length: usize, left: [u32; 4], right: [u32; 4], control: u8) -> Frame {
    let (lanes, status) = model(left, right, control);
    let mut after = finish(before, length);
    after.q[3] = vector(lanes);
    after.mxcsr |= status;
    if control & 0xf0 != 0 {
        after.fpcr &= !0x00c0_0000;
    }
    after
}

fn native(mut frame: Frame) -> Frame {
    frame.fpsr &= !0xbf;
    frame
}

fn instruction(control: u8, memory: bool, source: u8) -> Vec<u8> {
    let mut bytes = encoding(
        Some(0x66),
        0x3a40,
        3,
        if memory { 3 } else { source },
        memory,
        false,
    );
    bytes.push(control);
    bytes
}

fn check(left: [u32; 4], right: [u32; 4], control: u8, memory: bool, source: u8) {
    let instruction = instruction(control, memory, source);
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &instruction);
    let mut before = state(&fixture);
    before.q[3] = vector(left);
    if memory {
        fixture.write_bytes(SLOT as usize, &vector(right));
    } else if source == 7 {
        before.q[7] = vector(right);
    }
    let expected = expected(&before, instruction.len(), left, right, control);
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough),
        "control={control:#x} memory={memory} source={source}"
    );
    assert_eq!(
        native(actual),
        native(expected),
        "control={control:#x} memory={memory} source={source}"
    );
}

#[test]
fn every_control_and_alias_follows_the_fixed_pairwise_reduction() {
    let left = [0x3f80_0000, 0x4000_0000, 0x4040_0000, 0xc080_0000];
    let right = [0, 0xc000_0000, 0xc120_0000, 0x3f00_0000];
    for control in 0..=u8::MAX {
        check(left, right, control, false, 7);
        check(left, left, control, false, 3);
    }
    for control in [0x00, 0xff, 0x3f, 0xf3, 0x53] {
        check(left, right, control, true, 3);
    }
    let order = [0x4b80_0000, 0x3f80_0000, 0xcb80_0000, 0xbf80_0000];
    let ones = [0x3f80_0000; 4];
    let (lanes, status) = model(order, ones, 0xff);
    assert_eq!(lanes, [0; 4]);
    assert_eq!(status, 0x20);
    check(order, ones, 0xff, false, 7);
}

#[test]
fn nan_invalid_and_unselected_lanes_have_independent_status() {
    for (name, left, right, control, status, lanes) in [
        (
            "qnan",
            [0x7fc1_2345, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000],
            [0x3f80_0000; 4],
            0xff,
            0,
            [None, None, None, None],
        ),
        (
            "snan",
            [0x7f81_2345, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000],
            [0x3f80_0000; 4],
            0xff,
            1,
            [None, None, None, None],
        ),
        (
            "unselected-snan",
            [0x7f81_2345, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000],
            [0x3f80_0000; 4],
            0xe1,
            0,
            [Some(0x4040_0000), Some(0), Some(0), Some(0)],
        ),
        (
            "zero-inf",
            [0, 0x3f80_0000, 0x3f80_0000, 0x3f80_0000],
            [0x7f80_0000, 0, 0, 0],
            0x11,
            1,
            [Some(0xffc0_0000), Some(0), Some(0), Some(0)],
        ),
        (
            "inf-cancel",
            [0x7f80_0000, 0xff80_0000, 0, 0],
            [0x3f80_0000; 4],
            0x31,
            1,
            [Some(0xffc0_0000), Some(0), Some(0), Some(0)],
        ),
        (
            "empty-product",
            [0x7f81_2345; 4],
            [0x7f81_2345; 4],
            0x0f,
            0,
            [Some(0), Some(0), Some(0), Some(0)],
        ),
    ] {
        let instruction = instruction(control, false, 7);
        let mut fixture = Fixture::new(CAPACITY);
        let code = fixture.code(PC, &instruction);
        let mut before = state(&fixture);
        before.q[3] = vector(left);
        before.q[7] = vector(right);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough),
            "{name}"
        );
        for (lane, expected) in lanes.into_iter().enumerate() {
            let bits = u32::from_le_bytes(actual.q[3][lane * 4..lane * 4 + 4].try_into().unwrap());
            if let Some(expected) = expected {
                assert_eq!(bits, expected, "{name} lane={lane}");
            } else {
                assert!(f32::from_bits(bits).is_nan(), "{name} lane={lane}");
            }
        }
        let mut expected = finish(&before, instruction.len());
        expected.mxcsr |= status;
        if control & 0xf0 != 0 {
            expected.fpcr &= !0x00c0_0000;
        }
        actual.q[3] = [0; 16];
        expected.q[3] = [0; 16];
        assert_eq!(native(actual), native(expected), "{name}");
    }
}

#[test]
fn unmasked_dpps_exceptions_do_not_commit_destination_or_status() {
    for (input, mask, kind, code) in [
        (
            0x7f81_2345,
            0x80,
            ExitKind::X64InvalidOperation,
            linux_raw_sys::general::FPE_FLTINV as i32,
        ),
        (
            0x3fbe_147b,
            0x1000,
            ExitKind::X64InexactResult,
            linux_raw_sys::general::FPE_FLTRES as i32,
        ),
    ] {
        let input: u32 = input;
        let instruction = instruction(0x11, false, 7);
        let mut fixture = Fixture::new(CAPACITY);
        let executable = fixture.code(PC, &instruction);
        let mut before = state(&fixture);
        before.q[3][..4].copy_from_slice(&input.to_le_bytes());
        before.q[7][..4].copy_from_slice(&input.to_le_bytes());
        before.mxcsr &= !mask;
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&executable, &mut actual) else {
            panic!("unmasked DPPS exception did not fault")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (libc::SIGFPE, code, PC)
        );
        let mut expected = before;
        expected.fpcr &= !0x00c0_0000;
        expected.exit = kind.encode(instruction.len() as u8);
        assert_eq!(native(actual), native(expected));
    }
}

#[test]
fn dpps_memory_commit_publishes_the_selected_outputs_once() {
    let left = [0x3f80_0000, 0x4000_0000, 0x4040_0000, 0xc080_0000];
    let right = [0, 0xc000_0000, 0xc120_0000, 0x3f00_0000];
    let instruction = instruction(0x53, true, 3);
    let mut fixture = Fixture::new(CAPACITY);
    let artifact = Fixture::artifact(PC, &instruction, target());
    let point = artifact
        .state_points()
        .iter()
        .find(|point| point.memory)
        .unwrap();
    fixture.write_bytes(SLOT as usize, &vector(right));
    for (offset, after) in [(point.start, false), (point.end, true)] {
        let code = fixture.publish(artifact.with_trap(offset as usize));
        let mut before = state(&fixture);
        before.q[3] = vector(left);
        let mut actual = before.clone();
        let Stop::Fault(fault) = fixture.execute(&code, &mut actual) else {
            panic!("trap did not fire at {offset}")
        };
        assert_eq!(fault.signal(), libc::SIGTRAP);
        if after {
            assert_eq!(
                native(actual),
                native(expected(&before, instruction.len(), left, right, 0x53))
            );
        } else {
            assert_eq!(native(actual), native(before));
        }
    }
}
