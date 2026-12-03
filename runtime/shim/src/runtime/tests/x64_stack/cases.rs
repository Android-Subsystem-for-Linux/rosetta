use super::*;
use model::{Address, Case, Destination, Effect, Source};

impl Case {
    pub fn push_register(width: usize, register: u8) -> Self {
        let mut bytes = Self::prefix(width, register);
        bytes.push(0x50 | (register & 7));
        Self::new(
            format!("push-register-{register}-width-{width}"),
            bytes,
            width,
            Effect::Push(Source::Register(register)),
        )
    }

    pub fn pop_register(width: usize, register: u8) -> Self {
        let mut bytes = Self::prefix(width, register);
        bytes.push(0x58 | (register & 7));
        Self::new(
            format!("pop-register-{register}-width-{width}"),
            bytes,
            width,
            Effect::Pop(Destination::Register(register)),
        )
    }

    pub fn push_memory(width: usize) -> Self {
        let mut bytes = Self::prefix(width, 0);
        bytes.extend([0xff, 0x31]);
        let address = Address {
            base: Some(1),
            index: None,
            displacement: 0,
            address32: false,
            segment: None,
        };
        let mut case = Self::new(
            format!("push-memory-width-{width}"),
            bytes,
            width,
            Effect::Push(Source::Memory(address)),
        );
        case.registers.push((1, 0x400));
        case
    }

    pub fn pop_memory(width: usize) -> Self {
        let mut bytes = Self::prefix(width, 0);
        bytes.extend([0x8f, 0x01]);
        let address = Address {
            base: Some(1),
            index: None,
            displacement: 0,
            address32: false,
            segment: None,
        };
        let mut case = Self::new(
            format!("pop-memory-width-{width}"),
            bytes,
            width,
            Effect::Pop(Destination::Memory(address)),
        );
        case.registers.push((1, 0x600));
        case
    }

    pub fn leave(width: usize) -> Self {
        let mut bytes = Self::prefix(width, 0);
        bytes.push(0xc9);
        Self::new(format!("leave-width-{width}"), bytes, width, Effect::Leave)
    }

    pub fn registers() -> Vec<Self> {
        let mut cases = Vec::new();
        for width in [2, 8] {
            for register in 0..16 {
                for pop in [false, true] {
                    for group in [false, true] {
                        let mut bytes = Self::prefix(width, register);
                        if group {
                            bytes.extend([
                                if pop { 0x8f } else { 0xff },
                                (if pop { 0xc0 } else { 0xf0 }) | (register & 7),
                            ]);
                        } else {
                            bytes.push((if pop { 0x58 } else { 0x50 }) | (register & 7));
                        }
                        cases.push(Self::new(
                            format!("register-{register}-pop-{pop}-group-{group}-width-{width}"),
                            bytes,
                            width,
                            if pop {
                                Effect::Pop(Destination::Register(register))
                            } else {
                                Effect::Push(Source::Register(register))
                            },
                        ));
                    }
                }
            }
        }
        cases
    }

    fn prefix(width: usize, register: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        if width == 2 {
            bytes.push(0x66);
        }
        if register >= 8 {
            bytes.push(0x41);
        }
        bytes
    }

    pub fn immediates() -> Vec<Self> {
        let mut cases = Vec::new();
        for width in [2, 8] {
            for value in [0u8, 1, 0x7f, 0x80, 0xff] {
                let mut bytes = Self::prefix(width, 0);
                bytes.extend([0x6a, value]);
                cases.push(Self::new(
                    format!("imm8-{value:x}-width-{width}"),
                    bytes,
                    width,
                    Effect::Push(Source::Immediate(value as i8 as i64 as u64)),
                ));
            }
        }
        for value in [0u16, 1, 0x7fff, 0x8000, 0xffff] {
            let mut bytes = vec![0x66, 0x68];
            bytes.extend(value.to_le_bytes());
            cases.push(Self::new(
                format!("imm16-{value:x}"),
                bytes,
                2,
                Effect::Push(Source::Immediate(u64::from(value))),
            ));
        }
        for value in [0u32, 1, 0x7fff_ffff, 0x8000_0000, u32::MAX] {
            let mut bytes = vec![0x68];
            bytes.extend(value.to_le_bytes());
            cases.push(Self::new(
                format!("imm32-{value:x}"),
                bytes,
                8,
                Effect::Push(Source::Immediate(value as i32 as i64 as u64)),
            ));
        }
        cases
    }

    pub fn special() -> Vec<Self> {
        let mut cases = Vec::new();
        for (name, prefix, width) in [
            ("operand", vec![0x66], 2),
            ("rex-w", vec![0x48], 8),
            ("rex-w-wins", vec![0x66, 0x48], 8),
            ("legacy-cancels-rex", vec![0x48, 0x66], 2),
            ("address", vec![0x67], 8),
            ("fs-implicit", vec![0x64], 8),
            ("gs-implicit", vec![0x65], 8),
        ] {
            for (suffix, effect) in [
                (vec![0x50], Effect::Push(Source::Register(0))),
                (vec![0x58], Effect::Pop(Destination::Register(0))),
                (vec![0xc9], Effect::Leave),
            ] {
                let mut bytes = prefix.clone();
                bytes.extend(&suffix);
                cases.push(Self::new(
                    format!("{name}-{:02x}-width-{width}", suffix[0]),
                    bytes,
                    width,
                    effect,
                ));
            }
        }
        let mut carry = Self::new(
            "pop-sp-carry",
            vec![0x66, 0x5c],
            2,
            Effect::Pop(Destination::Register(4)),
        );
        carry.registers.push((4, 0xfffe));
        cases.push(carry);
        let mut leave = Self::new("leave16-full-rbp", vec![0x66, 0xc9], 2, Effect::Leave);
        leave.registers.push((5, 0x10020));
        cases.push(leave);
        cases.push(Self::new("leave64", vec![0xc9], 8, Effect::Leave));
        cases
    }

    pub fn memory() -> Vec<Self> {
        let mut cases = Vec::new();
        for width in [2, 8] {
            for pop in [false, true] {
                for displacement in [0, -(width as i8), width as i8] {
                    let mut bytes = Self::prefix(width, 0);
                    bytes.extend([
                        if pop { 0x8f } else { 0xff },
                        if pop { 0x44 } else { 0x74 },
                        0x24,
                        displacement as u8,
                    ]);
                    let address = Address {
                        base: Some(4),
                        index: None,
                        displacement: i64::from(displacement),
                        address32: false,
                        segment: None,
                    };
                    cases.push(Self::memory_case(
                        format!("rsp-memory-pop-{pop}-offset-{displacement}-width-{width}"),
                        bytes,
                        width,
                        pop,
                        address,
                    ));
                }
                cases.extend(Self::address_forms(width, pop));
            }
        }
        cases
    }

    fn memory_case(
        name: String,
        bytes: Vec<u8>,
        width: usize,
        pop: bool,
        address: Address,
    ) -> Self {
        Self::new(
            name,
            bytes,
            width,
            if pop {
                Effect::Pop(Destination::Memory(address))
            } else {
                Effect::Push(Source::Memory(address))
            },
        )
    }

    fn address_forms(width: usize, pop: bool) -> Vec<Self> {
        let mut cases = Vec::new();
        let opcode = if pop { 0x8f } else { 0xff };
        let group = if pop { 0 } else { 0x30 };
        for (name, prefixes, suffix, address, registers, tls) in [
            (
                "fs-sib",
                vec![0x64],
                vec![0x44 | group, 0x88, 5],
                Address {
                    base: Some(0),
                    index: Some((1, 4)),
                    displacement: 5,
                    address32: false,
                    segment: Some(2),
                },
                vec![(0, 0x300), (1, 3)],
                vec![(2, 0x1000)],
            ),
            (
                "gs-rsp-sib",
                vec![0x65],
                vec![0x44 | group, 0x4c, 5],
                Address {
                    base: Some(4),
                    index: Some((1, 2)),
                    displacement: 5,
                    address32: false,
                    segment: Some(3),
                },
                vec![(1, 3)],
                vec![(3, 0x1000)],
            ),
            (
                "address32-rsp",
                vec![0x67],
                vec![0x04 | group, 0x24],
                Address {
                    base: Some(4),
                    index: None,
                    displacement: 0,
                    address32: true,
                    segment: None,
                },
                vec![],
                vec![],
            ),
            (
                "address32-fs-noise",
                vec![0x64, 0x67],
                vec![0x44 | group, 0x88, 0x10],
                Address {
                    base: Some(0),
                    index: Some((1, 4)),
                    displacement: 0x10,
                    address32: true,
                    segment: Some(2),
                },
                vec![(0, 0xdead_beef_0000_0300), (1, 0xcafe_babe_0000_0003)],
                vec![(2, 0x1000)],
            ),
        ] {
            let mut bytes = Self::prefix(width, 0);
            bytes.extend(prefixes);
            bytes.push(opcode);
            bytes.extend(suffix);
            let mut case = Self::memory_case(
                format!("{name}-pop-{pop}-width-{width}"),
                bytes,
                width,
                pop,
                address,
            );
            case.registers = registers;
            case.tls = tls;
            cases.push(case);
        }
        let mut bytes = Self::prefix(width, 0);
        let next = PC + bytes.len() as u64 + 6;
        bytes.extend([opcode, group | 5]);
        bytes.extend((0x400i32 - next as i32).to_le_bytes());
        cases.push(Self::memory_case(
            format!("rip-memory-pop-{pop}-width-{width}"),
            bytes,
            width,
            pop,
            Address::at(0x400),
        ));
        cases
    }

    pub fn all() -> Vec<Self> {
        let mut cases = Self::registers();
        cases.extend(Self::immediates());
        cases.extend(Self::special());
        cases.extend(Self::memory());
        cases
    }
}
