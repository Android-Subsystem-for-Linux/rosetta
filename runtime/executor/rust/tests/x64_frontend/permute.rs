//! PDEP/PEXT 的源、掩码与 VEX 操作数位置。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn pdep_and_pext_keep_source_and_mask_in_their_actual_places() {
    for (third, kind, width) in [
        (0x73, BitPermuteKind::Deposit, Width::Word),
        (0xf3, BitPermuteKind::Deposit, Width::Double),
        (0x72, BitPermuteKind::Extract, Width::Word),
        (0xf2, BitPermuteKind::Extract, Width::Double),
    ] {
        for memory in [false, true] {
            let bytes = [0xc4, 0xe2, third, 0xf5, if memory { 0x03 } else { 0xc3 }];
            assert_eq!(
                frontend::decode(Isa::X64, &bytes, 0x8000, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::X64BitPermute {
                    kind,
                    destination: Register::Gpr(0),
                    source: Register::Gpr(1),
                    mask: if memory {
                        Operand::Memory(Address {
                            base: Value::Register(Register::Gpr(3)),
                            index: None,
                            displacement: 0,
                            address_width: AddressWidth::Bits64,
                            segment: None,
                        })
                    } else {
                        Operand::Value(Value::Register(Register::Gpr(3)))
                    },
                    width,
                }
            );
        }
    }
}
