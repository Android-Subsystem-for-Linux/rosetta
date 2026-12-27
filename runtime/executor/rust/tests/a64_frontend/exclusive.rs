use shim::{
    frontend::{self, DecodeError},
    ir::{
        Address, AddressWidth, ExitKind, LoadExtension, MemoryAddress, Operation, Ordering,
        Register, Value, Width,
    },
    source::Isa,
    target::A64Features,
};

fn decode(word: u32) -> Result<Operation, DecodeError> {
    frontend::a64::decode(&word.to_le_bytes(), 0x1000, A64Features::new(false, false))
        .map(|instruction| instruction.operation)
}

fn data(index: u32) -> Register {
    if index == 31 {
        Register::Zero
    } else {
        Register::Gpr(index as u8)
    }
}

#[test]
fn exclusive_loads_preserve_width_acquire_and_sp_zr_distinction() {
    for (word, width) in [
        (0x085f_7c00u32, Width::Byte),
        (0x485f_7c00, Width::Half),
        (0x885f_7c00, Width::Word),
        (0xc85f_7c00, Width::Double),
    ] {
        for acquire in [false, true] {
            for destination in 0..32 {
                for rn in [0, 16, 17, 18, 27, 28, 30, 31, destination] {
                    assert_eq!(
                        decode(word | (u32::from(acquire) << 15) | (rn << 5) | destination)
                            .unwrap(),
                        Operation::ExclusiveLoad {
                            destination: data(destination),
                            base: if rn == 31 { Register::Sp } else { data(rn) },
                            width,
                            acquire,
                        }
                    );
                }
            }
        }
    }
}

#[test]
fn exclusive_stores_choose_undef_for_status_data_or_base_overlap() {
    for (word, width) in [
        (0x0800_7c00u32, Width::Byte),
        (0x4800_7c00, Width::Half),
        (0x8800_7c00, Width::Word),
        (0xc800_7c00, Width::Double),
    ] {
        for release in [false, true] {
            for status in 0..32 {
                for source in [0, 3, 16, 17, 18, 27, 28, 30, 31, status] {
                    for rn in [0, 16, 17, 18, 27, 28, 30, 31, status] {
                        let word =
                            word | (u32::from(release) << 15) | (status << 16) | (rn << 5) | source;
                        let expected = if status == source || (status == rn && rn != 31) {
                            Operation::Exit {
                                kind: ExitKind::UndefinedInstruction,
                                target: Value::Immediate(0x1000),
                                condition: None,
                            }
                        } else {
                            Operation::ExclusiveStore {
                                status: data(status),
                                source: data(source),
                                base: if rn == 31 { Register::Sp } else { data(rn) },
                                width,
                                release,
                            }
                        };
                        assert_eq!(decode(word).unwrap(), expected, "{word:08x}");
                    }
                }
            }
        }
    }
}

#[test]
fn ordered_accesses_are_regular_acquire_release_memory_operations() {
    for (load_word, store_word, width) in [
        (0x08df_fc00u32, 0x089f_fc00, Width::Byte),
        (0x48df_fc00, 0x489f_fc00, Width::Half),
        (0x88df_fc00, 0x889f_fc00, Width::Word),
        (0xc8df_fc00, 0xc89f_fc00, Width::Double),
    ] {
        for rt in 0..32 {
            for rn in [0, 16, 17, 18, 27, 28, 31, rt] {
                let address = MemoryAddress::Offset(Address {
                    base: Value::Register(if rn == 31 { Register::Sp } else { data(rn) }),
                    index: None,
                    displacement: 0,
                    address_width: AddressWidth::Bits64,
                    segment: None,
                });
                assert_eq!(
                    decode(load_word | (rn << 5) | rt).unwrap(),
                    Operation::Load {
                        destination: data(rt),
                        address,
                        width,
                        extension: LoadExtension::Zero,
                        ordering: Ordering::Acquire,
                    }
                );
                assert_eq!(
                    decode(store_word | (rn << 5) | rt).unwrap(),
                    Operation::Store {
                        source: Value::Register(data(rt)),
                        address,
                        width,
                        ordering: Ordering::Release,
                    }
                );
            }
        }
    }
}

#[test]
fn single_register_instructions_ignore_architecturally_unused_fields() {
    for word in [0x885f_7c41u32, 0xc85f_fc41, 0x88df_fc41, 0xc89f_fc41] {
        let canonical = decode(word).unwrap();
        for rs in [0, 1, 17, 31] {
            for rt2 in [0, 2, 18, 31] {
                let altered = (word & !0x001f_7c00) | (rs << 16) | (rt2 << 10);
                assert_eq!(decode(altered).unwrap(), canonical, "{altered:08x}");
            }
        }
    }
    for word in [0x8803_7c41u32, 0xc803_fc41] {
        for rt2 in 0..32 {
            assert_eq!(
                decode((word & !0x7c00) | (rt2 << 10)).unwrap(),
                decode(word).unwrap()
            );
        }
    }
}

#[test]
fn clrex_preserves_all_legal_crm_options() {
    for option in 0..16 {
        assert_eq!(
            decode(0xd503_305f | (u32::from(option) << 8)).unwrap(),
            Operation::ClearExclusive { option }
        );
    }
}

#[test]
fn other_atomic_families_remain_explicitly_unsupported() {
    // CASP; LDLAR and STLLR.
    for word in [0x0820_7c82, 0x88df_7c41, 0x889f_7c41] {
        assert!(
            matches!(
                decode(word),
                Err(DecodeError::Unsupported {
                    isa: Isa::A64,
                    pc: 0x1000,
                    ..
                })
            ),
            "{word:08x}"
        );
    }
}

#[test]
fn exclusive_pairs_decode_widths_orderings_and_overlap_rules() {
    for (word, width, acquire) in [
        (0x887f_0400u32, Width::Word, false),
        (0x887f_8400, Width::Word, true),
        (0xc87f_0400, Width::Double, false),
        (0xc87f_8400, Width::Double, true),
    ] {
        assert_eq!(
            decode(word).unwrap(),
            Operation::ExclusiveLoadPair {
                destinations: [Register::Gpr(0), Register::Gpr(1)],
                base: Register::Gpr(0),
                width,
                acquire,
            },
            "{word:08x}"
        );
    }
    for (word, width, release) in [
        (0x8822_0400u32, Width::Word, false),
        (0x8822_8400, Width::Word, true),
        (0xc822_0400, Width::Double, false),
        (0xc822_8400, Width::Double, true),
    ] {
        assert_eq!(
            decode(word).unwrap(),
            Operation::ExclusiveStorePair {
                status: Register::Gpr(2),
                sources: [Register::Gpr(0), Register::Gpr(1)],
                base: Register::Gpr(0),
                width,
                release,
            },
            "{word:08x}"
        );
    }
}
