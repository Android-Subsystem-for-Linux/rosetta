//! x86-64-v3 / 模块 B.2+C 前端译码边界：UD0/1/2、VEX.L `#UD`/`LIG`、VSIB 与 `x64_features`。
use shim::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::*,
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target, X64AddressWidth},
};

fn decode(bytes: &[u8]) -> Result<Operation, DecodeError> {
    frontend::x64::decode(bytes, 0x8000).map(|i| i.operation)
}

#[test]
fn ud0_ud1_ud2_always_decode_to_invalid_even_with_prefixes() {
    for bytes in [
        &[0x0f, 0x0b][..],             // ud2
        &[0xf3, 0x0f, 0x0b][..],       // rep ud2
        &[0xf0, 0x0f, 0x0b][..],       // lock ud2
        &[0x0f, 0xb9, 0xc0][..],       // ud1 eax, eax
        &[0x0f, 0xff, 0xc0][..],       // ud0 eax, eax
        &[0xf2, 0x0f, 0xb9, 0xc0][..], // repne ud1
    ] {
        assert!(
            matches!(decode(bytes), Err(DecodeError::Invalid { .. })),
            "bytes={bytes:02x?}"
        );
    }
}

#[test]
fn vex_l1_on_128_only_and_bmi_and_l0_on_256_only_raise_invalid() {
    // 严格 128-bit VEX 指令置 VEX.L=1 须触发 #UD (DecodeError::Invalid)。
    for bytes in [
        &[0xc5, 0xfc, 0xae, 0x13][..],             // vldmxcsr [rbx] with L=1
        &[0xc5, 0xfc, 0xae, 0x1b][..],             // vstmxcsr [rbx] with L=1
        &[0xc4, 0xe3, 0x75, 0x21, 0xd3, 0][..],    // vinsertps with L=1
        &[0xc4, 0xe3, 0x7d, 0x17, 0xc8, 0][..],    // vextractps with L=1
        &[0xc4, 0xe3, 0x75, 0x41, 0xd3, 0x33][..], // vdppd with L=1
        &[0xc4, 0xe2, 0x7d, 0x41, 0xd3][..],       // vphminposuw with L=1
        &[0xc4, 0xe2, 0x75, 0xdc, 0xd3][..],       // vaesenc with L=1
        &[0xc4, 0xe3, 0x75, 0x44, 0xd3, 0][..],    // vpclmulqdq with L=1
        &[0xc5, 0xfd, 0x6e, 0xc0][..],             // vmovd with L=1
        &[0xc5, 0xfe, 0x7e, 0xc1][..],             // vmovq with L=1
        &[0xc4, 0xe2, 0x74, 0xf2, 0xc3][..],       // andn with L=1
        &[0xc4, 0xe2, 0x74, 0xf7, 0xc3][..],       // bextr with L=1
        &[0xc4, 0xe2, 0x74, 0xf5, 0xc3][..],       // bzhi with L=1
        &[0xc4, 0xe2, 0x7f, 0xf6, 0xc3][..],       // mulx with L=1
        &[0xc4, 0xe2, 0x75, 0xf7, 0xc3][..],       // shlx with L=1
        &[0xc4, 0xe3, 0x7f, 0xf0, 0xc1, 1][..],    // rorx with L=1
    ] {
        assert!(
            matches!(decode(bytes), Err(DecodeError::Invalid { .. })),
            "expected Invalid for L=1 bytes={bytes:02x?}, got={:?}",
            decode(bytes)
        );
    }

    // 严格 256-bit VEX 指令置 VEX.L=0 须触发 #UD (DecodeError::Invalid)。
    for bytes in [
        &[0xc4, 0xe2, 0x79, 0x19, 0x03][..],       // vbroadcastsd L=0
        &[0xc4, 0xe2, 0x79, 0x1a, 0x03][..],       // vbroadcastf128 L=0
        &[0xc4, 0xe2, 0x79, 0x5a, 0x03][..],       // vbroadcasti128 L=0
        &[0xc4, 0xe3, 0x71, 0x06, 0xd3, 0x20][..], // vperm2f128 L=0
        &[0xc4, 0xe3, 0xf9, 0x00, 0xc1, 0xe4][..], // vpermq L=0
        &[0xc4, 0xe3, 0x79, 0x19, 0xc1, 0x01][..], // vextractf128 L=0
    ] {
        assert!(
            matches!(decode(bytes), Err(DecodeError::Invalid { .. })),
            "expected Invalid for L=0 bytes={bytes:02x?}, got={:?}",
            decode(bytes)
        );
    }
}

#[test]
fn scalar_vex_ignores_vex_l_and_decodes_narrow() {
    // VADDSS xmm2, xmm1, xmm3 with VEX.L=1: C5 F6 58 D3
    assert!(matches!(
        decode(&[0xc5, 0xf6, 0x58, 0xd3]),
        Ok(Operation::Vex {
            operation: VectorOp::FpBinary { scalar: true, .. },
            wide: false,
        })
    ));
    // VFMADD213SS/SD (0xA9) 与 VFMSUB213SS/SD (0xAB) 须译为 SecondFirstThird，绕开 yaxpeax 2.2 表错。
    for (bytes, want_kind, want_width) in [
        (
            &[0xc4, 0xe2, 0x75, 0xa9, 0xd3][..],
            VectorFmaKind::Add,
            Width::Word,
        ),
        (
            &[0xc4, 0xe2, 0xf1, 0xa9, 0xd3][..],
            VectorFmaKind::Add,
            Width::Double,
        ),
        (
            &[0xc4, 0xe2, 0x71, 0xab, 0xd3][..],
            VectorFmaKind::Sub,
            Width::Word,
        ),
        (
            &[0xc4, 0xe2, 0xf5, 0xab, 0xd3][..],
            VectorFmaKind::Sub,
            Width::Double,
        ),
    ] {
        assert_eq!(
            decode(bytes).unwrap(),
            Operation::Vex {
                operation: VectorOp::Fma {
                    kind: want_kind,
                    order: VectorFmaOrder::SecondFirstThird,
                    destination: 2,
                    second: 1,
                    third: VectorSource::Register(3),
                    width: want_width,
                    scalar: true,
                },
                wide: false,
            }
        );
    }
    // VRSQRTSS xmm2, xmm1, xmm3 with VEX.L=1: C5 F6 52 D3
    assert!(matches!(
        decode(&[0xc5, 0xf6, 0x52, 0xd3]),
        Ok(Operation::Vex {
            operation: VectorOp::FpUnary {
                kind: VectorFpUnary::ReciprocalSquareRootScalar,
                ..
            },
            wide: false,
        })
    ));
}

#[test]
fn gather_vsib_handles_xmm4_xmm12_baseless_disp32_and_overlap_ud() {
    // VGATHERDPS xmm1, [rax + xmm4*4], xmm2 -> C4 E2 69 92 0C A0
    assert_eq!(
        decode(&[0xc4, 0xe2, 0x69, 0x92, 0x0c, 0xa0]).unwrap(),
        Operation::X64Gather {
            destination: 1,
            mask: 2,
            index: 4,
            base: Value::Register(Register::Gpr(0)),
            displacement: 0,
            scale: 2,
            address_width: AddressWidth::Bits64,
            segment: None,
            index_width: Width::Word,
            element_width: Width::Word,
            wide: false,
        }
    );
    // VGATHERDPS ymm1, [rax + ymm12*4], ymm2 -> C4 A2 6D 92 0C A0 (VEX.X=0 => idx bit3=1 => ymm12)
    assert_eq!(
        decode(&[0xc4, 0xa2, 0x6d, 0x92, 0x0c, 0xa0]).unwrap(),
        Operation::X64Gather {
            destination: 1,
            mask: 2,
            index: 12,
            base: Value::Register(Register::Gpr(0)),
            displacement: 0,
            scale: 2,
            address_width: AddressWidth::Bits64,
            segment: None,
            index_width: Width::Word,
            element_width: Width::Word,
            wide: true,
        }
    );
    // Base-less disp32: VGATHERDPS xmm1, [xmm4*4 + 0x2000], xmm2 -> C4 E2 69 92 0C A5 00 20 00 00
    assert_eq!(
        decode(&[0xc4, 0xe2, 0x69, 0x92, 0x0c, 0xa5, 0x00, 0x20, 0x00, 0x00]).unwrap(),
        Operation::X64Gather {
            destination: 1,
            mask: 2,
            index: 4,
            base: Value::Immediate(0),
            displacement: 0x2000,
            scale: 2,
            address_width: AddressWidth::Bits64,
            segment: None,
            index_width: Width::Word,
            element_width: Width::Word,
            wide: false,
        }
    );
    // 寄存器重叠或缺少 VSIB 字节触发 #UD：dst==mask、dst==idx、mask==idx、非 SIB ModRM
    for bytes in [
        &[0xc4, 0xe2, 0x71, 0x92, 0x0c, 0xa0][..], // dst=1, mask=1, idx=4
        &[0xc4, 0xe2, 0x69, 0x92, 0x24, 0xa0][..], // dst=4, mask=2, idx=4
        &[0xc4, 0xe2, 0x59, 0x92, 0x0c, 0xa0][..], // dst=1, mask=4, idx=4
        &[0xc4, 0xe2, 0x69, 0x92, 0x08][..],       // modrm=0x08 ([rax], no VSIB)
        &[0xc4, 0xe2, 0x69, 0x92, 0xc8][..],       // modrm=0xc8 (reg, no VSIB)
    ] {
        assert!(
            matches!(decode(bytes), Err(DecodeError::Invalid { .. })),
            "overlap must #UD: {bytes:02x?}"
        );
    }
}

#[test]
fn x64_features_marks_ymm_for_wide_gather_f16c_and_xsaveopt() {
    let feat = A64Features::new(false, false);
    let target = Target::new(feat, feat)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let compile = |bytes: &[u8]| {
        Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), target)
            .unwrap()
            .x64_features()
    };
    // 128-bit gather / VCVTPS2PH do not require YMM save.
    assert_eq!(compile(&[0xc4, 0xe2, 0x69, 0x92, 0x0c, 0xa0]), 0);
    assert_eq!(compile(&[0xc4, 0xe3, 0x79, 0x1d, 0xc8, 0x00]), 0);
    // 256-bit gather / VCVTPS2PH / XSAVEOPT mark X64_FEATURE_YMM.
    assert_ne!(
        compile(&[0xc4, 0xe2, 0x6d, 0x92, 0x0c, 0xa0]) & Frame::X64_FEATURE_YMM,
        0
    );
    assert_ne!(
        compile(&[0xc4, 0xe3, 0x7d, 0x1d, 0xc8, 0x00]) & Frame::X64_FEATURE_YMM,
        0
    );
    assert_ne!(compile(&[0x0f, 0xae, 0x33]) & Frame::X64_FEATURE_YMM, 0);
}

#[test]
fn maskmovdqu_and_vmaskmovdqu_decode_and_enforce_ud_constraints() {
    let expected = |register, mask, address_width, segment| VectorOp::MaskMemory {
        direction: MemoryDirection::Store,
        register,
        mask,
        address: Address {
            base: Value::Register(Register::Gpr(7)),
            index: None,
            displacement: 0,
            address_width,
            segment,
        },
        width: Width::Byte,
    };

    assert_eq!(
        decode(&[0x66, 0x0f, 0xf7, 0xc1]).unwrap(),
        Operation::Vector(expected(0, 1, AddressWidth::Bits64, None))
    );
    assert_eq!(
        decode(&[0x67, 0x64, 0x66, 0x0f, 0xf7, 0xc1]).unwrap(),
        Operation::Vector(expected(0, 1, AddressWidth::Bits32, Some(Tls::Fs)))
    );
    assert_eq!(
        decode(&[0xc5, 0xf9, 0xf7, 0xc1]).unwrap(),
        Operation::Vex {
            operation: expected(0, 1, AddressWidth::Bits64, None),
            wide: false,
        }
    );
    // C4 41 79 F7 C1: VMASKMOVDQU xmm8, xmm9 (R=0, X=1, B=0, map=0F, vvvv=1111, L=0, pp=66)
    assert_eq!(
        decode(&[0xc4, 0x41, 0x79, 0xf7, 0xc1]).unwrap(),
        Operation::Vex {
            operation: expected(8, 9, AddressWidth::Bits64, None),
            wide: false,
        }
    );
    assert_eq!(
        frontend::decode(
            Isa::X86,
            &[0x66, 0x0f, 0xf7, 0xc1],
            0x8000,
            A64Features::new(false, false)
        )
        .unwrap()
        .operation,
        Operation::Vector(expected(0, 1, AddressWidth::Bits32, None))
    );

    // #UD: VEX.L=1、VEX.vvvv != 1111b（2/3 字节 VEX）、内存 ModRM。
    for bytes in [
        &[0xc5, 0xfd, 0xf7, 0xc1][..],
        &[0xc5, 0xf1, 0xf7, 0xc1][..],
        &[0xc4, 0xe1, 0x71, 0xf7, 0xc1][..],
        &[0x66, 0x0f, 0xf7, 0x00][..],
        &[0xc5, 0xf9, 0xf7, 0x00][..],
    ] {
        assert!(
            matches!(decode(bytes), Err(DecodeError::Invalid { .. })),
            "expected Invalid for bytes={bytes:02x?}, got={:?}",
            decode(bytes)
        );
    }
}
