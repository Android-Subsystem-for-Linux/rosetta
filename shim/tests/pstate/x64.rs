//! A64 的 NZCV 合并不能改变独立的 x64 RFLAGS 物化路径。

use super::*;
use shim::ir::{
    Binary, CarryBinaryKind, DoubleShiftKind, MultiplyKind, RotateKind, ShiftKind, Width,
};

#[test]
fn x64_binary_completion_preserves_control_flags_and_ignores_host_pstate() {
    let code = artifact(Isa::X64, &[0x48, 0x01, 0xd8]); // add rax,rbx
    let point = &code.state_points()[0];
    assert!(
        code.layouts()[point.layout as usize]
            .complete_binary
            .is_some()
    );
    for host_flags in [0, u64::MAX, 0xa120_1000] {
        let mut saved = Frame::new(Isa::X64);
        saved.flags = 0x202;
        saved.gpr[0] = u64::MAX;
        saved.gpr[3] = 1;
        let result = code
            .recover(point.start, &native(&saved, host_flags), &saved, false)
            .unwrap();
        assert_eq!(result.gpr[0], 0);
        assert_eq!(result.flags, 0x257);
        assert_eq!(result.deferred, [0; 4]);
    }
}

#[test]
fn ordinary_x64_recovery_uses_native_deferred_operands_not_a64_nzcv() {
    let code = artifact(Isa::X64, &[0x48, 0x89, 0xd8]); // mov rax,rbx
    let point = &code.state_points()[0];
    assert!(
        code.layouts()[point.layout as usize]
            .complete_binary
            .is_none()
    );
    let mut saved = Frame::new(Isa::X64);
    saved.flags = 0x202;
    for host_flags in [0, u64::MAX, 0xa120_1000] {
        let mut host = native(&saved, host_flags);
        host.gpr[19..23].copy_from_slice(&[u64::MAX, 1, 0, 25]);
        let result = code.recover(point.start, &host, &saved, false).unwrap();
        assert_eq!(result.flags, 0x257);
        assert_eq!(result.deferred, [0; 4]);
    }
}

struct Boundary {
    name: &'static str,
    kind: Binary,
    width: Width,
    values: [u64; 3],
    flags: u64,
}

const NARROW_BOUNDARIES: [Boundary; 16] = [
    Boundary {
        name: "byte unsigned wrap",
        kind: Binary::Add,
        width: Width::Byte,
        values: [0xff, 1, 0],
        flags: 0x55,
    },
    Boundary {
        name: "half unsigned wrap",
        kind: Binary::Add,
        width: Width::Half,
        values: [0xffff, 1, 0],
        flags: 0x55,
    },
    Boundary {
        name: "byte signed overflow has odd parity",
        kind: Binary::Add,
        width: Width::Byte,
        values: [0x7f, 1, 0x80],
        flags: 0x890,
    },
    Boundary {
        name: "half signed overflow has even parity",
        kind: Binary::Add,
        width: Width::Half,
        values: [0x7fff, 1, 0x8000],
        flags: 0x894,
    },
    Boundary {
        name: "byte negative wrap",
        kind: Binary::Add,
        width: Width::Byte,
        values: [0x80, 0x80, 0],
        flags: 0x845,
    },
    Boundary {
        name: "half negative wrap",
        kind: Binary::Add,
        width: Width::Half,
        values: [0x8000, 0x8000, 0],
        flags: 0x845,
    },
    Boundary {
        name: "byte borrow",
        kind: Binary::Sub,
        width: Width::Byte,
        values: [0, 1, 0xff],
        flags: 0x95,
    },
    Boundary {
        name: "half borrow",
        kind: Binary::Sub,
        width: Width::Half,
        values: [0, 1, 0xffff],
        flags: 0x95,
    },
    Boundary {
        name: "byte negative minus positive",
        kind: Binary::Sub,
        width: Width::Byte,
        values: [0x80, 1, 0x7f],
        flags: 0x810,
    },
    Boundary {
        name: "half negative minus positive",
        kind: Binary::Sub,
        width: Width::Half,
        values: [0x8000, 1, 0x7fff],
        flags: 0x814,
    },
    Boundary {
        name: "byte logical zero",
        kind: Binary::And,
        width: Width::Byte,
        values: [1, 2, 0],
        flags: 0x44,
    },
    Boundary {
        name: "half logical negative",
        kind: Binary::And,
        width: Width::Half,
        values: [0xffff, 0x8000, 0x8000],
        flags: 0x84,
    },
    Boundary {
        name: "byte signed OR",
        kind: Binary::Or,
        width: Width::Byte,
        values: [0x80, 1, 0x81],
        flags: 0x84,
    },
    Boundary {
        name: "half OR zero",
        kind: Binary::Or,
        width: Width::Half,
        values: [0, 0, 0],
        flags: 0x44,
    },
    Boundary {
        name: "byte XOR all bits",
        kind: Binary::Xor,
        width: Width::Byte,
        values: [0xaa, 0x55, 0xff],
        flags: 0x84,
    },
    Boundary {
        name: "half XOR negative",
        kind: Binary::Xor,
        width: Width::Half,
        values: [0x8000, 1, 0x8001],
        flags: 0x80,
    },
];

#[test]
fn narrow_deferred_records_match_independent_boundary_flags() {
    for case in NARROW_BOUNDARIES {
        let mask = (1u64 << case.width.bits()) - 1;
        for upper in [0, !mask] {
            let mut frame = Frame::new(Isa::X64);
            frame.flags = 0x1_0000_0202 | (!case.flags & 0x8d5);
            let [left, right, result] = case.values.map(|value| value | upper);
            frame.deferred = [
                left,
                right,
                result,
                (case.kind as u64 + 1) | ((case.width as u64) << 3),
            ];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.flags, 0x1_0000_0202 | case.flags, "{}", case.name);
            assert_eq!(frame.deferred, [0; 4], "{}", case.name);
        }
    }
}

#[test]
fn shift_deferred_records_apply_architectural_count_masks() {
    for width in [Width::Byte, Width::Half, Width::Word, Width::Double] {
        for kind in [ShiftKind::Left, ShiftKind::Right, ShiftKind::Arithmetic] {
            let mut frame = Frame::new(Isa::X64);
            frame.flags = 0x1_0000_0202;
            frame.deferred = [
                u64::MAX,
                if width == Width::Double { 64 } else { 32 },
                u64::MAX,
                kind.flag_tag(width),
            ];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.flags, 0x1_0000_0202, "{kind:?} {width:?}");
            assert_eq!(frame.deferred, [0; 4], "{kind:?} {width:?}");
        }
    }
}

#[test]
fn multiply_deferred_records_distinguish_signed_and_unsigned_high_halves() {
    for width in [Width::Byte, Width::Half, Width::Word, Width::Double] {
        let sign = 1u64 << (width.bits() - 1);
        for (kind, high, low, overflow) in [
            (MultiplyKind::Unsigned, 0, 0, false),
            (MultiplyKind::Unsigned, 1, 0, true),
            (MultiplyKind::Signed, 0, 1, false),
            (MultiplyKind::Signed, u64::MAX, sign, false),
            (MultiplyKind::Signed, 0, sign, true),
            (MultiplyKind::Signed, u64::MAX, 0, true),
        ] {
            let mut frame = Frame::new(Isa::X64);
            frame.flags = 0x202;
            frame.deferred = [high, 0, low, kind.flag_tag(width)];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.flags & 1, u64::from(overflow), "{kind:?} {width:?}");
            assert_eq!(
                frame.flags & 0x800,
                u64::from(overflow) << 11,
                "{kind:?} {width:?}"
            );
            assert_eq!(frame.deferred, [0; 4]);
        }
    }
}

#[test]
fn inc_dec_deferred_records_use_the_captured_not_computed_carry() {
    for kind in [Binary::Add, Binary::Sub] {
        for captured in [false, true] {
            let mut frame = Frame::new(Isa::X64);
            frame.flags = 0x202;
            frame.deferred = [
                u64::from(u32::MAX),
                1,
                0,
                kind.flag_tag(Width::Word) | 0x20 | (u64::from(captured) << 6),
            ];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.flags & 1, u64::from(captured), "{kind:?}");
            assert_eq!(frame.deferred, [0; 4]);
        }
    }
}

#[test]
fn undefined_deferred_tags_fail_without_modifying_the_frame() {
    for tag in [
        8,
        0x100,
        0x101,
        0x1a8,
        0x201,
        0x280,
        0x300,
        0x401,
        0x480,
        0x500,
        0x800,
        0x801,
        0x900,
        16,
        24,
        32,
        35,
        36,
        37,
        65,
        66,
        71,
        79,
        87,
        95,
        102,
        110,
        118,
        126,
        134,
        135,
        u64::MAX,
    ] {
        let mut frame = Frame::new(Isa::X64);
        frame.flags = 0x1_0000_0202;
        frame.deferred = [0xff, 1, 0, tag];
        let before = frame.clone();
        assert!(frame.materialize_flags().is_err(), "tag={tag:#x}");
        assert_eq!(frame, before);
    }
}

#[test]
fn rotate_tags_cover_all_directions_and_widths() {
    for kind in [
        RotateKind::Left,
        RotateKind::Right,
        RotateKind::CarryLeft,
        RotateKind::CarryRight,
    ] {
        for width in [Width::Byte, Width::Half, Width::Word, Width::Double] {
            let mut frame = Frame::new(Isa::X64);
            frame.deferred = [0x81, 1 | 0x40 | (0xd5 << 8), 3, kind.flag_tag(width)];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.deferred, [0; 4], "{kind:?} {width:?}");
        }
    }
}

#[test]
fn carry_tags_cover_add_subtract_and_both_old_carry_values() {
    for kind in [CarryBinaryKind::Add, CarryBinaryKind::Subtract] {
        for old_carry in [0, 1] {
            let mut frame = Frame::new(Isa::X64);
            frame.deferred = [0x7f, 1, 0x80, kind.flag_tag(Width::Byte) | (old_carry << 6)];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.deferred, [0; 4]);
        }
    }
}

#[test]
fn double_shift_tags_reject_byte_and_cover_real_widths() {
    for kind in [DoubleShiftKind::Left, DoubleShiftKind::Right] {
        for width in [Width::Half, Width::Word, Width::Double] {
            let mut frame = Frame::new(Isa::X64);
            frame.deferred = [0x8001, 1, 0xdead_beef, kind.flag_tag(width)];
            frame.materialize_flags().unwrap();
            assert_eq!(frame.deferred, [0; 4]);
        }
    }
}

#[test]
fn incoming_sign_condition_tests_all_four_architectural_sign_bits() {
    let code = artifact(Isa::X64, &[0x78, 0x10]);
    let mut bits = Vec::new();
    for word in code.code().as_chunks::<4>().0 {
        let word = u32::from_le_bytes(*word);
        if word & 0x7e00_0000 == 0x3600_0000 && word & 31 == 21 {
            bits.push(((word >> 19) & 31) | ((word >> 26) & 32));
        }
    }
    bits.sort_unstable();
    bits.dedup();
    assert_eq!(bits, [7, 15, 31, 63]);
}
