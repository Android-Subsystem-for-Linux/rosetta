//! 完整标量 LSE RMW 九族，不以某一程序碰到的 SWP/LDADD 代替实现范围。
#[path = "a64_rmw/emission.rs"]
mod emission;
use shim::{frontend, ir::*, target::A64Features};

const OPERATIONS: [(u32, Rmw); 9] = [
    (0x3820_0041, Rmw::Add),
    (0x3820_1041, Rmw::Clear),
    (0x3820_2041, Rmw::Xor),
    (0x3820_3041, Rmw::Set),
    (0x3820_4041, Rmw::SignedMax),
    (0x3820_5041, Rmw::SignedMin),
    (0x3820_6041, Rmw::UnsignedMax),
    (0x3820_7041, Rmw::UnsignedMin),
    (0x3820_8041, Rmw::Swap),
];

#[test]
fn nine_families_keep_all_widths_and_original_memory_order_bits() {
    for (opcode, kind) in OPERATIONS {
        for (size, width) in [
            (0, Width::Byte),
            (1, Width::Half),
            (2, Width::Word),
            (3, Width::Double),
        ] {
            for order in 0..4 {
                let word = opcode | (size << 30) | (order << 22);
                let actual = frontend::a64::decode(
                    &word.to_le_bytes(),
                    0x1000,
                    A64Features::new(false, true),
                )
                .unwrap();
                assert_eq!(
                    actual.operation,
                    Operation::AtomicRmw {
                        kind,
                        source: Register::Gpr(0),
                        destination: Register::Gpr(1),
                        base: Register::Gpr(2),
                        width,
                        acquire: order & 2 != 0,
                        release: order & 1 != 0
                    }
                );
                assert_eq!(
                    frontend::a64::decode(
                        &word.to_le_bytes(),
                        0x1000,
                        A64Features::new(false, false)
                    )
                    .unwrap()
                    .operation,
                    Operation::Exit {
                        kind: ExitKind::UndefinedInstruction,
                        target: Value::Immediate(0x1000),
                        condition: None
                    }
                );
            }
        }
    }
}

#[test]
fn store_aliases_zero_sources_sp_and_overlapping_operands_stay_distinct() {
    for (opcode, kind) in OPERATIONS {
        for (rs, rt, rn) in [
            (31, 0, 2),
            (0, 31, 2),
            (31, 31, 31),
            (16, 17, 28),
            (18, 18, 18),
            (0, 1, 1),
        ] {
            let word = (opcode & !0x3ff) | (3 << 30) | (3 << 22) | (rs << 16) | (rn << 5) | rt;
            let register = |index| {
                if index == 31 {
                    Register::Zero
                } else {
                    Register::Gpr(index as u8)
                }
            };
            assert_eq!(
                frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, true))
                    .unwrap()
                    .operation,
                Operation::AtomicRmw {
                    kind,
                    source: register(rs),
                    destination: register(rt),
                    base: if rn == 31 { Register::Sp } else { register(rn) },
                    width: Width::Double,
                    acquire: true,
                    release: true
                }
            );
        }
    }
}

#[test]
fn other_atomic_extensions_and_pair_cas_are_not_accepted_as_scalar_rmw() {
    for word in [
        0x3820_9041u32,
        0x3820_a041,
        0x3820_b041,
        0x3820_c041,
        0x4820_7c82,
    ] {
        assert!(
            frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, true))
                .is_err(),
            "{word:08x}"
        );
    }
}
