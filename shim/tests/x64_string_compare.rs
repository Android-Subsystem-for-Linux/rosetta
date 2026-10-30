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
            }
        );
    }
}
