//! CRC32 的独立 Castagnoli 模型与四种输入宽度。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, finish, state};
use super::*;
use crate::ir::Width;

fn model(mut crc: u32, value: u64, width: Width) -> u32 {
    for byte in value
        .to_le_bytes()
        .into_iter()
        .take(usize::from(width.bits() / 8))
    {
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
}

#[test]
fn crc32_matches_software_model_for_all_widths() {
    for native_crc in [true, false] {
        let compile_target = if native_crc {
            let feat = crate::target::A64Features::new(false, false).with_crc(true);
            crate::target::Target::new(feat, crate::target::A64Features::new(false, false))
                .unwrap()
                .with_x64_address_width(crate::target::X64AddressWidth::Bits48)
        } else {
            target()
        };
        for (bytes, width, initial, value) in [
            (
                &[0xf2, 0x0f, 0x38, 0xf0, 0xc1][..],
                Width::Byte,
                0_u64,
                10_u64,
            ),
            (
                &[0x66, 0xf2, 0x0f, 0x38, 0xf1, 0xc1][..],
                Width::Half,
                0x2d6e_6356,
                0x8765,
            ),
            (
                &[0xf2, 0x0f, 0x38, 0xf1, 0xc1][..],
                Width::Word,
                0x2d6e_6356,
                0x1234_5678,
            ),
            (
                &[0xf2, 0x48, 0x0f, 0x38, 0xf1, 0xc1][..],
                Width::Double,
                0x2d6e_6356,
                0xff12_3456_7890,
            ),
        ] {
            let mut fixture = Fixture::new(CAPACITY);
            let mut before = state(&fixture);
            before.gpr[0] = initial;
            before.gpr[1] = value;
            let code = fixture.publish(Fixture::artifact(PC, bytes, compile_target));
            let mut actual = before.clone();
            assert_eq!(
                fixture.execute(&code, &mut actual),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            let mut expected = finish(&before, bytes.len());
            expected.gpr[0] = u64::from(model(initial as u32, value, width));
            assert_eq!(actual, expected, "native_crc={native_crc} width={width:?}");
        }
    }
}

#[test]
fn crc32_memory_source_uses_exact_input_width() {
    for native_crc in [true, false] {
        let compile_target = if native_crc {
            let feat = crate::target::A64Features::new(false, false).with_crc(true);
            crate::target::Target::new(feat, crate::target::A64Features::new(false, false))
                .unwrap()
                .with_x64_address_width(crate::target::X64AddressWidth::Bits48)
        } else {
            target()
        };
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &[0x65, 0x87, 0xaa, 0xbb]);
        let mut before = state(&fixture);
        before.gpr[0] = 0x2d6e_6356;
        let bytes = &[0x66, 0xf2, 0x0f, 0x38, 0xf1, 0x03][..];
        let code = fixture.publish(Fixture::artifact(PC, bytes, compile_target));
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        let mut expected = finish(&before, bytes.len());
        expected.gpr[0] = u64::from(model(0x2d6e_6356, 0x8765, Width::Half));
        assert_eq!(actual, expected, "native_crc={native_crc}");
    }
}
