//! 由真实 Source 产生的纯整数完成描述，同样遵守 guest PSTATE/NZCV 边界。

use super::*;
use shim::ir::Flags;

#[test]
fn non_flag_setting_binary_completion_keeps_host_nzcv_and_guest_other_bits() {
    let code = artifact(Isa::A64, &0x9100_0420u32.to_le_bytes()); // add x0,x1,#1
    let point = code
        .state_points()
        .iter()
        .find(|point| {
            code.layouts()[point.layout as usize]
                .complete_binary
                .as_deref()
                .is_some_and(|operation| operation.flags == Flags::Preserve)
        })
        .unwrap();
    for bit in 0..64 {
        for nzcv in 0u64..16 {
            let mut saved = Frame::new(Isa::A64);
            saved.flags = (1u64 << bit) | 0x5000_0000;
            saved.gpr[1] = 0x7fff_ffff_ffff_ffff;
            let host = native(&saved, !Frame::NZCV_MASK | (nzcv << 28));
            let result = code.recover(point.start, &host, &saved, false).unwrap();
            assert_eq!(result.gpr[0], 0x8000_0000_0000_0000);
            assert_eq!(result.pc, 0x1004);
            assert_eq!(result.flags & Frame::NZCV_MASK, nzcv << 28);
            assert_eq!(
                result.flags & !Frame::NZCV_MASK,
                saved.flags & !Frame::NZCV_MASK
            );
        }
    }
}

#[test]
fn flag_setting_binary_completion_uses_computed_nzcv_without_erasing_guest_pstate() {
    for (word, left, value, nzcv) in [
        (
            0xb100_0420u32,
            0x7fff_ffff_ffff_ffffu64,
            0x8000_0000_0000_0000,
            0x9000_0000,
        ),
        (0xb100_0420, u64::MAX, 0, 0x6000_0000),
        (0x3100_0420, 0xffff_ffff, 0, 0x6000_0000),
        (0x3100_0420, 0x7fff_ffff, 0x8000_0000, 0x9000_0000),
        (
            0xf100_0420,
            0x8000_0000_0000_0000,
            0x7fff_ffff_ffff_ffff,
            0x3000_0000,
        ),
        (0x7100_0420, 0, 0xffff_ffff, 0x8000_0000),
    ] {
        let code = artifact(Isa::A64, &word.to_le_bytes());
        let point = code
            .state_points()
            .iter()
            .find(|point| {
                code.layouts()[point.layout as usize]
                    .complete_binary
                    .as_deref()
                    .is_some_and(|operation| operation.flags == Flags::A64)
            })
            .unwrap();
        for bit in 0..64 {
            let mut saved = Frame::new(Isa::A64);
            saved.flags = (1u64 << bit) | 0xf000_0000;
            saved.gpr[1] = left;
            for flags in [0, u64::MAX, 0x1234_5678_9abc_def0] {
                let result = code
                    .recover(point.start, &native(&saved, flags), &saved, false)
                    .unwrap();
                assert_eq!(result.gpr[0], value, "{word:08x}");
                assert_eq!(result.pc, 0x1004);
                assert_eq!(result.flags & Frame::NZCV_MASK, nzcv, "{word:08x}");
                assert_eq!(
                    result.flags & !Frame::NZCV_MASK,
                    saved.flags & !Frame::NZCV_MASK
                );
            }
        }
    }
}
