use super::*;

fn instruction(operation: Operation) -> Instruction {
    Instruction {
        pc: 0x1000,
        length: 4,
        x64_isa: X64Isa::Base,
        operation,
    }
}

#[test]
fn all_address_condition_and_tls_inputs_contribute_in_stable_slot_order() {
    let instructions = [
        instruction(Operation::ExclusiveLoad {
            destination: Register::Gpr(16),
            base: Register::Sp,
            width: Width::Double,
            acquire: true,
        }),
        instruction(Operation::Binary {
            kind: Binary::Or,
            destination: Some(BinaryDestination::Register(Register::Gpr(28))),
            left: Operand::Value(Value::Register(Register::Gpr(17))),
            right: Operand::Value(Value::Register(Register::Gpr(0))),
            width: Width::Double,
            flags: Flags::Preserve,
        }),
        instruction(Operation::Load {
            destination: Register::Gpr(3),
            address: MemoryAddress::Offset(Address {
                base: Value::Register(Register::Gpr(18)),
                index: Some(AddressIndex {
                    register: Register::Gpr(27),
                    extend: Extend::Lsl,
                    shift: 3,
                }),
                displacement: 0,
                address_width: AddressWidth::Bits64,
                segment: Some(Tls::Gs),
            }),
            width: Width::Double,
            extension: LoadExtension::Zero,
            ordering: Ordering::Plain,
        }),
        instruction(Operation::TlsRead {
            destination: Register::Gpr(16),
            slot: Tls::Tpidr,
        }),
        instruction(Operation::Exit {
            kind: ExitKind::Call,
            target: Value::Immediate(0x2000),
            condition: Some(Condition::Bit {
                register: Register::Gpr(28),
                bit: 2,
                nonzero: true,
            }),
        }),
    ];
    let (gpr, q, slots) = Aliases::usage(&instructions).unwrap();
    assert_eq!(
        gpr,
        [0, 3, 16, 17, 18, 27, 28, 30]
            .into_iter()
            .fold(0, |mask, index| mask | (1 << index))
    );
    assert_eq!(q, 0);
    assert_eq!(
        slots,
        [
            Slot::Register(Register::Gpr(16)),
            Slot::Register(Register::Gpr(28)),
            Slot::Register(Register::Gpr(17)),
            Slot::Register(Register::Gpr(18)),
            Slot::Register(Register::Gpr(27)),
            Slot::Tls(Tls::Gs),
            Slot::Tls(Tls::Tpidr),
        ]
    );
}

#[test]
fn actual_simd_operands_include_wrapping_groups_and_scalar_aliases_only() {
    let instructions = [
        // TBL v0.16b,{v31.16b,v0.16b},v5.16b.
        instruction(Operation::A64 {
            word: 0x4e05_23e0,
            registers: [None; 4],
            reads: 0,
            writes: 0,
        }),
        // FMOV d2,x16; the frontend records its actual GPR Rn separately.
        instruction(Operation::A64 {
            word: 0x9e67_0202,
            registers: [None, Some(Register::Gpr(16)), None, None],
            reads: 2,
            writes: 0,
        }),
        instruction(Operation::SimdMemory {
            direction: MemoryDirection::Store,
            registers: SimdRegisters::Pair(31, 3),
            address: MemoryAddress::Indexed {
                base: Register::Sp,
                offset: 16,
                mode: IndexMode::Post,
            },
            width: SimdWidth::Quad,
            aligned: false,
        }),
    ];
    let (gpr, q, slots) = Aliases::usage(&instructions).unwrap();
    assert_eq!(gpr, 1 << 16);
    assert_eq!(q, (1 << 31) | (1 << 5) | (1 << 3) | (1 << 2) | 1);
    assert_eq!(slots, [Slot::Register(Register::Gpr(16))]);
}

#[test]
fn non_simd_system_words_do_not_require_another_decoder_feature_gate() {
    let (_, q, slots) = Aliases::usage(&[instruction(Operation::A64 {
        word: 0xd503_415f, // MSR DIT,#1, accepted by the explicit system frontend.
        registers: [None; 4],
        reads: 0,
        writes: 0,
    })])
    .unwrap();
    assert_eq!(q, 0);
    assert!(slots.is_empty());
}

#[test]
fn exclusive_pair_tracks_all_operands_and_rejects_invalid_registers() {
    let (gpr, q, slots) = Aliases::usage(&[
        instruction(Operation::ExclusiveLoadPair {
            destinations: [Register::Gpr(16), Register::Gpr(17)],
            base: Register::Sp,
            width: Width::Double,
            acquire: true,
        }),
        instruction(Operation::ExclusiveStorePair {
            status: Register::Gpr(27),
            sources: [Register::Gpr(18), Register::Zero],
            base: Register::Gpr(0),
            width: Width::Word,
            release: true,
        }),
    ])
    .unwrap();
    assert_eq!(
        gpr,
        [0, 16, 17, 18, 27]
            .into_iter()
            .fold(0, |mask, index| mask | (1 << index))
    );
    assert_eq!(q, 0);
    assert_eq!(
        slots,
        [
            Slot::Register(Register::Gpr(16)),
            Slot::Register(Register::Gpr(17)),
            Slot::Register(Register::Gpr(27)),
            Slot::Register(Register::Gpr(18)),
        ]
    );
    assert!(matches!(
        Aliases::usage(&[instruction(Operation::ExclusiveLoadPair {
            destinations: [Register::Gpr(31), Register::Gpr(1)],
            base: Register::Gpr(0),
            width: Width::Double,
            acquire: false,
        })]),
        Err(CompileError::Register)
    ));
}

#[test]
fn invalid_ir_register_is_not_masked_into_a_different_slot() {
    assert!(matches!(
        Aliases::usage(&[instruction(Operation::ExclusiveLoad {
            destination: Register::Gpr(31),
            base: Register::Gpr(0),
            width: Width::Word,
            acquire: false,
        })]),
        Err(CompileError::Register)
    ));
}
