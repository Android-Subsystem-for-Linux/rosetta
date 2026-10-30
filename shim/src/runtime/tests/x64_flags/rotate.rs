//! 连续普通旋转复用前一条记录中的保留状态位；预期独立按 ISA 语义计算。
use super::*;
use crate::{
    ir::{RotateKind, ShiftKind, Width},
    runtime::tests::x64_fixture::Fixture,
};

const PC: u64 = 0x9000;
const CAPACITY: usize = 128 * 1024;

fn encode(width: Width, kind: RotateKind, count: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    if width == Width::Half {
        bytes.push(0x66);
    }
    if width == Width::Double {
        bytes.push(0x48);
    }
    bytes.extend([
        if width == Width::Byte { 0xc0 } else { 0xc1 },
        0xc3 | ((kind as u8) << 3),
        count,
    ]);
    bytes
}

fn rotate(width: Width, kind: RotateKind, value: u64, count: u8) -> u64 {
    let bits = u32::from(width.bits());
    let count = u32::from(count) % bits;
    let value = value & width.mask();
    let result = match kind {
        RotateKind::Left => (value << count) | (value >> (bits - count)),
        RotateKind::Right => (value >> count) | (value << (bits - count)),
        RotateKind::CarryLeft | RotateKind::CarryRight => unreachable!("plain rotate only"),
    };
    result & width.mask()
}

fn encode_shift(width: Width, kind: ShiftKind, count: u8) -> Vec<u8> {
    let mut bytes = encode(width, RotateKind::Left, count);
    let operation = match kind {
        ShiftKind::Left => 4,
        ShiftKind::Right => 5,
        ShiftKind::Arithmetic => 7,
    };
    let index = bytes.len() - 2;
    bytes[index] = 0xc3 | (operation << 3);
    bytes
}

fn shift(width: Width, kind: ShiftKind, value: u64, count: u8) -> u64 {
    let bits = u32::from(width.bits());
    let count = u32::from(count);
    let value = value & width.mask();
    let result = match kind {
        ShiftKind::Left => value << count,
        ShiftKind::Right => value >> count,
        ShiftKind::Arithmetic => {
            let signed = ((value << (64 - bits)) as i64) >> (64 - bits);
            (signed >> count) as u64
        }
    };
    result & width.mask()
}

fn result_status(width: Width, result: u64) -> u64 {
    u64::from((result as u8).count_ones().is_multiple_of(2)) << 2
        | u64::from(result & width.mask() == 0) << 6
        | u64::from(result & (1 << (width.bits() - 1)) != 0) << 7
}

#[test]
fn consecutive_plain_rotates_preserve_status_and_compute_the_new_carry() {
    for width in [Width::Byte, Width::Half, Width::Word, Width::Double] {
        for first in [RotateKind::Left, RotateKind::Right] {
            for second in [RotateKind::Left, RotateKind::Right] {
                let mut bytes = encode(width, first, 3);
                bytes.extend(encode(width, second, 5));
                bytes.extend([0x9c, 0x58]); // PUSHFQ；POP RAX，强制观察完整RFLAGS。
                for input_flags in 0..32u64 {
                    let mut fixture = Fixture::new(CAPACITY);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(false)));
                    let original = 0x1234_5678_9abc_def0_u64;
                    let mut state = fixture.state(PC, 0x10000);
                    state.gpr[3] = original;
                    state.flags = OPAQUE | input_flags;
                    let first_result = rotate(width, first, original, 3);
                    let result = rotate(width, second, first_result, 5);
                    let carry = u64::from(match second {
                        RotateKind::Left => result & 1 != 0,
                        RotateKind::Right => result & (1 << (width.bits() - 1)) != 0,
                        _ => unreachable!("plain rotate only"),
                    });
                    let status = (input_flags & 0xd4) | carry;
                    let mut expected_gpr = result;
                    if matches!(width, Width::Byte | Width::Half) {
                        expected_gpr |= original & !width.mask();
                    }
                    let mut actual = state.clone();
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{width:?} {first:?} {second:?}"
                    );
                    let flags_pc = PC + bytes.len() as u64 - 2;
                    if actual.pc == flags_pc {
                        let resume = fixture.code(flags_pc, &bytes[(flags_pc - PC) as usize..]);
                        assert_eq!(
                            fixture.execute(&resume, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "resume {width:?} {first:?} {second:?}"
                        );
                    }
                    assert_eq!(actual.pc, PC + bytes.len() as u64);
                    assert_eq!(
                        actual.gpr[3], expected_gpr,
                        "{width:?} {first:?} {second:?} flags={input_flags:#x}"
                    );
                    assert_eq!(
                        actual.flags & 0xd5,
                        status,
                        "frame {width:?} {first:?} {second:?} flags={input_flags:#x} rax={:#x} deferred={:x?}",
                        actual.gpr[0],
                        actual.deferred
                    );
                    assert_eq!(
                        actual.gpr[0] & 0xd5,
                        status,
                        "stack {width:?} {first:?} {second:?} flags={input_flags:#x} frame={:#x}",
                        actual.flags
                    );
                    assert_eq!(actual.deferred, [0; 4]);
                }
            }
        }
    }
}

#[test]
fn shift_then_plain_rotate_reuses_result_status_across_moves() {
    for width in [Width::Byte, Width::Half, Width::Word, Width::Double] {
        for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
            for second in [RotateKind::Left, RotateKind::Right] {
                let mut bytes = encode_shift(width, kind, 3);
                bytes.extend([0x48, 0x89, 0xd8]); // MOV RAX,RBX，不改写RFLAGS。
                bytes.extend(encode(width, second, 5));
                bytes.extend([0x9c, 0x58]);
                for original in [0, 1, 0xf0, 0x1234_5678_9abc_def0, u64::MAX] {
                    let mut fixture = Fixture::new(CAPACITY);
                    let code =
                        fixture.publish(Fixture::artifact(PC, &bytes, Fixture::x64_target(false)));
                    let mut state = fixture.state(PC, 0x10000);
                    state.gpr[3] = original;
                    state.flags = OPAQUE | 0x8d5;
                    let shifted = shift(width, kind, original, 3);
                    let result = rotate(width, second, shifted, 5);
                    let carry = u64::from(match second {
                        RotateKind::Left => result & 1 != 0,
                        RotateKind::Right => result & (1 << (width.bits() - 1)) != 0,
                        _ => unreachable!("plain rotate only"),
                    });
                    let status = result_status(width, shifted) | carry;
                    let mut expected_gpr = result;
                    if matches!(width, Width::Byte | Width::Half) {
                        expected_gpr |= original & !width.mask();
                    }
                    let mut actual = state.clone();
                    assert_eq!(
                        fixture.execute(&code, &mut actual),
                        Stop::Boundary(ExitKind::Fallthrough),
                        "{width:?} {kind:?} {second:?}"
                    );
                    let flags_pc = PC + bytes.len() as u64 - 2;
                    if actual.pc == flags_pc {
                        let resume = fixture.code(flags_pc, &bytes[(flags_pc - PC) as usize..]);
                        assert_eq!(
                            fixture.execute(&resume, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough),
                            "resume {width:?} {kind:?} {second:?}"
                        );
                    }
                    assert_eq!(actual.pc, PC + bytes.len() as u64);
                    assert_eq!(actual.gpr[3], expected_gpr, "{width:?} {kind:?} {second:?}");
                    assert_eq!(
                        actual.gpr[0] & 0xd5,
                        status,
                        "{width:?} {kind:?} {second:?} original={original:#x} actual={:#x}",
                        actual.gpr[0]
                    );
                    assert_eq!(actual.deferred, [0; 4]);
                }
            }
        }
    }
}
