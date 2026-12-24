use shim::{frontend, ir::*};

fn decode(bytes: &[u8]) -> Operation {
    frontend::x64::decode(bytes, 0x8000).unwrap().operation
}

fn address() -> Address {
    Address {
        base: Value::Register(Register::Gpr(3)),
        index: None,
        displacement: 0,
        address_width: AddressWidth::Bits64,
        segment: None,
    }
}

#[test]
fn constants_map_to_exact_shared_descriptions() {
    for (byte, constant) in [
        (0xe8, X87Constant::One),
        (0xe9, X87Constant::Log2Ten),
        (0xea, X87Constant::Log2E),
        (0xeb, X87Constant::Pi),
        (0xec, X87Constant::Log10Two),
        (0xed, X87Constant::NaturalLogTwo),
        (0xee, X87Constant::Zero),
    ] {
        assert_eq!(
            decode(&[0xd9, byte]),
            Operation::X87(X87Operation::Load {
                source: X87Source::Constant(constant),
            })
        );
    }
}

#[test]
fn stack_and_memory_forms_keep_width_and_pop() {
    assert_eq!(
        decode(&[0xd9, 0xc2]),
        Operation::X87(X87Operation::Load {
            source: X87Source::Stack(2),
        })
    );
    for (bytes, width) in [
        (&[0xd9, 0x03][..], X87Width::Single),
        (&[0xdd, 0x03][..], X87Width::Double),
        (&[0xdb, 0x2b][..], X87Width::Extended),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Load {
                source: X87Source::Memory {
                    address: address(),
                    width,
                },
            })
        );
    }
    for (bytes, pop) in [(&[0xdd, 0xd3][..], false), (&[0xdd, 0xdb][..], true)] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Store {
                destination: X87Destination::Stack(3),
                pop,
            })
        );
    }
    assert_eq!(
        decode(&[0xdb, 0x3b]),
        Operation::X87(X87Operation::Store {
            destination: X87Destination::Memory {
                address: address(),
                width: X87Width::Extended,
            },
            pop: true,
        })
    );
    for (bytes, width, pop) in [
        (&[0xd9, 0x13][..], X87Width::Single, false),
        (&[0xd9, 0x1b][..], X87Width::Single, true),
        (&[0xdd, 0x13][..], X87Width::Double, false),
        (&[0xdd, 0x1b][..], X87Width::Double, true),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Store {
                destination: X87Destination::Memory {
                    address: address(),
                    width,
                },
                pop,
            })
        );
    }
}

#[test]
fn sign_operations_keep_absolute_flag() {
    assert_eq!(
        decode(&[0xd9, 0xe0]),
        Operation::X87(X87Operation::Sign { absolute: false })
    );
    assert_eq!(
        decode(&[0xd9, 0xfa]),
        Operation::X87(X87Operation::SquareRoot)
    );
    assert_eq!(
        decode(&[0xd9, 0xfc]),
        Operation::X87(X87Operation::RoundIntegral)
    );
    assert_eq!(
        decode(&[0xd9, 0xc9]),
        Operation::X87(X87Operation::Exchange { other: 1 })
    );
}

#[test]
fn comparisons_keep_order_result_domain_and_pop_count() {
    for (bytes, ordered, result, pop) in [
        (&[0xdb, 0xf2][..], true, X87CompareResult::Rflags, 0),
        (&[0xdf, 0xf2][..], true, X87CompareResult::Rflags, 1),
        (&[0xdb, 0xea][..], false, X87CompareResult::Rflags, 0),
        (&[0xdf, 0xea][..], false, X87CompareResult::Rflags, 1),
        (&[0xda, 0xe9][..], false, X87CompareResult::Status, 2),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Compare {
                other: X87Source::Stack(if pop == 2 { 1 } else { 2 }),
                ordered,
                result,
                pop,
            })
        );
    }
}

#[test]
fn integer_loads_keep_source_width_and_signedness() {
    for (bytes, width) in [
        (&[0xdf, 0x03][..], Width::Half),
        (&[0xdb, 0x03][..], Width::Word),
        (&[0xdf, 0x2b][..], Width::Double),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Load {
                source: X87Source::IntegerMemory {
                    address: address(),
                    width,
                },
            })
        );
    }
}

#[test]
fn binary_operations_keep_direction_pop_and_memory_source_type() {
    for (bytes, kind, destination, source, pop) in [
        (
            &[0xd8, 0xc1][..],
            X87Binary::Add,
            0,
            X87Source::Stack(1),
            false,
        ),
        (
            &[0xdc, 0xc1][..],
            X87Binary::Add,
            1,
            X87Source::Stack(0),
            false,
        ),
        (
            &[0xde, 0xc1][..],
            X87Binary::Add,
            1,
            X87Source::Stack(0),
            true,
        ),
        (
            &[0xd8, 0xe1][..],
            X87Binary::Subtract,
            0,
            X87Source::Stack(1),
            false,
        ),
        (
            &[0xd8, 0xe9][..],
            X87Binary::ReverseSubtract,
            0,
            X87Source::Stack(1),
            false,
        ),
        (
            &[0xdc, 0xe9][..],
            X87Binary::Subtract,
            1,
            X87Source::Stack(0),
            false,
        ),
        (
            &[0xde, 0xe1][..],
            X87Binary::ReverseSubtract,
            1,
            X87Source::Stack(0),
            true,
        ),
        (
            &[0xd8, 0xc9][..],
            X87Binary::Multiply,
            0,
            X87Source::Stack(1),
            false,
        ),
        (
            &[0xde, 0xc9][..],
            X87Binary::Multiply,
            1,
            X87Source::Stack(0),
            true,
        ),
        (
            &[0xd8, 0xf1][..],
            X87Binary::Divide,
            0,
            X87Source::Stack(1),
            false,
        ),
        (
            &[0xd8, 0xf9][..],
            X87Binary::ReverseDivide,
            0,
            X87Source::Stack(1),
            false,
        ),
        (
            &[0xde, 0xf1][..],
            X87Binary::ReverseDivide,
            1,
            X87Source::Stack(0),
            true,
        ),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Binary {
                kind,
                destination,
                source,
                pop,
            }),
            "bytes={bytes:02x?}"
        );
    }
    for (bytes, source) in [
        (
            &[0xd8, 0x03][..],
            X87Source::Memory {
                address: address(),
                width: X87Width::Single,
            },
        ),
        (
            &[0xdc, 0x03][..],
            X87Source::Memory {
                address: address(),
                width: X87Width::Double,
            },
        ),
        (
            &[0xda, 0x03][..],
            X87Source::IntegerMemory {
                address: address(),
                width: Width::Word,
            },
        ),
        (
            &[0xde, 0x03][..],
            X87Source::IntegerMemory {
                address: address(),
                width: Width::Half,
            },
        ),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::Binary {
                kind: X87Binary::Add,
                destination: 0,
                source,
                pop: false,
            })
        );
    }
}

#[test]
fn integer_stores_keep_width_pop_and_truncation() {
    for (bytes, width, truncate) in [
        (&[0xdf, 0x0b][..], Width::Half, true),
        (&[0xdb, 0x0b][..], Width::Word, true),
        (&[0xdd, 0x0b][..], Width::Double, true),
        (&[0xdf, 0x1b][..], Width::Half, false),
        (&[0xdb, 0x1b][..], Width::Word, false),
        (&[0xdf, 0x3b][..], Width::Double, false),
    ] {
        assert_eq!(
            decode(bytes),
            Operation::X87(X87Operation::StoreInteger {
                address: address(),
                width,
                pop: true,
                truncate,
            })
        );
    }
}
