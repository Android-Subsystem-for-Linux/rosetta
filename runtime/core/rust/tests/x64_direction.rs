//! CLD/STD 的 DF 译码。
use shim::{frontend, ir::*, source::Isa, target::A64Features};

#[test]
fn cld_and_std_decode_direction() {
    for (byte, set) in [(0xfc, false), (0xfd, true)] {
        assert_eq!(
            frontend::decode(Isa::X64, &[byte], 0x7000, A64Features::new(false, false))
                .unwrap()
                .operation,
            Operation::X64DirectionFlag { set }
        );
    }
}
