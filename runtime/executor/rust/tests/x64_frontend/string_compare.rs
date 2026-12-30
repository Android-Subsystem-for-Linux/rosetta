use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

#[test]
fn string_compare_forms_keep_length_mode_and_result_domain() {
    for (opcode, implicit, result) in [
        (0x61, false, StringCompareResult::Index),
        (0x60, false, StringCompareResult::Mask),
        (0x63, true, StringCompareResult::Index),
        (0x62, true, StringCompareResult::Mask),
    ] {
        assert_eq!(
            decode(&[0x66, 0x0f, 0x3a, opcode, 0xc1, 0x04]),
            Operation::X64StringCompare {
                implicit,
                result,
                left: 0,
                right: VectorSource::Register(1),
                control: 4,
                vex: false,
            }
        );
        // VEX 128-bit VPCMP{E,I}STR{I,M}
        assert_eq!(
            decode(&[0xc4, 0xe3, 0x79, opcode, 0xc1, 0x04]),
            Operation::X64StringCompare {
                implicit,
                result,
                left: 0,
                right: VectorSource::Register(1),
                control: 4,
                vex: true,
            }
        );
        // 传统 SSE 内存操作数亦不要求 16 B 对齐（Intel SDM Type 4 特例，含 llhttp `66 41 0f 3a 61 06 14`）。
        assert_eq!(
            decode(&[0x66, 0x41, 0x0f, 0x3a, opcode, 0x06, 0x14]),
            Operation::X64StringCompare {
                implicit,
                result,
                left: 0,
                right: VectorSource::Memory {
                    address: Address {
                        base: Value::Register(Register::Gpr(14)),
                        index: None,
                        displacement: 0,
                        address_width: AddressWidth::Bits64,
                        segment: None,
                    },
                    aligned: false,
                },
                control: 0x14,
                vex: false,
            }
        );
        // VEX.L=1 必须触发 #UD (DecodeError::Invalid)
        assert!(matches!(
            frontend::x64::decode(&[0xc4, 0xe3, 0x7d, opcode, 0xc1, 0x04], 0x8000),
            Err(frontend::DecodeError::Invalid { .. })
        ));
    }
}
