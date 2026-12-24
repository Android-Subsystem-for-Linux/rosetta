//! CMPXCHG16B 的 REX.W、内存目的和 LOCK 译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

fn decode(bytes: &[u8]) -> Result<Instruction, shim::frontend::DecodeError> {
    frontend::decode(Isa::X64, bytes, 0x8000, A64Features::new(false, false))
}

#[test]
fn cmpxchg16b_decodes_rex_w_memory_and_lock() {
    for locked in [false, true] {
        let mut bytes = Vec::new();
        if locked {
            bytes.push(0xf0);
        }
        bytes.extend([0x48, 0x0f, 0xc7, 0x0f]);
        assert_eq!(
            decode(&bytes).unwrap().operation,
            Operation::X64Cmpxchg16b {
                address: Address {
                    base: Value::Register(Register::Gpr(7)),
                    index: None,
                    displacement: 0,
                    address_width: AddressWidth::Bits64,
                    segment: None,
                },
                locked,
            }
        );
    }
    assert!(decode(&[0x48, 0x0f, 0xc7, 0xcf]).is_err());
    assert!(decode(&[0x0f, 0xc7, 0x0f]).is_ok());
}
