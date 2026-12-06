//! 两种合法串行顺序的手算结果；普通写入固定修改字节4。
use super::*;
const PEER_VALUE: u64 = (PEER_BYTE as u64) << 32;
const PEER_MASK: u64 = 0xff << 32;

struct RegisterCase {
    index: usize,
    input: u64,
    results: [u64; 2],
}

struct OperationCase {
    name: &'static str,
    bytes: &'static [u8],
    source: u64,
    flags: u64,
    results: [u64; 2],
    result_flags: [u64; 2],
    registers: &'static [RegisterCase],
}

const XADD: OperationCase = OperationCase {
    name: "xadd",
    bytes: &[0xf0, 0x48, 0xf, 0xc1, 0x13],
    source: 1,
    flags: 0x202,
    results: [1, PEER_VALUE + 1],
    result_flags: [0x202, 0x202],
    registers: &[RegisterCase {
        index: 2,
        input: 1,
        results: [0, PEER_VALUE],
    }],
};

const OPERATIONS: &[OperationCase] = &[
    XADD,
    OperationCase {
        name: "add",
        bytes: &[0xf0, 0x48, 0x1, 0x13],
        source: 1,
        flags: 0x202,
        results: [1, PEER_VALUE + 1],
        result_flags: [0x202, 0x202],
        registers: &[],
    },
    OperationCase {
        name: "adc",
        bytes: &[0xf0, 0x48, 0x11, 0x13],
        source: 0,
        flags: 0x203,
        results: [1, PEER_VALUE + 1],
        result_flags: [0x202, 0x202],
        registers: &[],
    },
    OperationCase {
        name: "sub",
        bytes: &[0xf0, 0x48, 0x29, 0x13],
        source: 1,
        flags: 0x202,
        results: [u64::MAX, PEER_VALUE - 1],
        result_flags: [0x297, 0x216],
        registers: &[],
    },
    OperationCase {
        name: "sbb",
        bytes: &[0xf0, 0x48, 0x19, 0x13],
        source: 0,
        flags: 0x203,
        results: [u64::MAX, PEER_VALUE - 1],
        result_flags: [0x297, 0x216],
        registers: &[],
    },
    OperationCase {
        name: "and",
        bytes: &[0xf0, 0x48, 0x21, 0x13],
        source: u64::MAX - 1,
        flags: 0x202,
        results: [0, PEER_VALUE],
        result_flags: [0x246, 0x206],
        registers: &[],
    },
    OperationCase {
        name: "or",
        bytes: &[0xf0, 0x48, 0x9, 0x13],
        source: 1,
        flags: 0x202,
        results: [1, PEER_VALUE + 1],
        result_flags: [0x202, 0x202],
        registers: &[],
    },
    OperationCase {
        name: "xor",
        bytes: &[0xf0, 0x48, 0x31, 0x13],
        source: 1,
        flags: 0x202,
        results: [1, PEER_VALUE + 1],
        result_flags: [0x202, 0x202],
        registers: &[],
    },
    OperationCase {
        name: "inc",
        bytes: &[0xf0, 0x48, 0xff, 0x3],
        source: 1,
        flags: 0x203,
        results: [1, PEER_VALUE + 1],
        result_flags: [0x203, 0x203],
        registers: &[],
    },
    OperationCase {
        name: "dec",
        bytes: &[0xf0, 0x48, 0xff, 0xb],
        source: 1,
        flags: 0x203,
        results: [u64::MAX, PEER_VALUE - 1],
        result_flags: [0x297, 0x217],
        registers: &[],
    },
    OperationCase {
        name: "neg",
        bytes: &[0xf0, 0x48, 0xf7, 0x1b],
        source: 1,
        flags: 0x202,
        results: [0, 0u64.wrapping_sub(PEER_VALUE)],
        result_flags: [0x246, 0x287],
        registers: &[],
    },
    OperationCase {
        name: "not",
        bytes: &[0xf0, 0x48, 0xf7, 0x13],
        source: 1,
        flags: 0xad7,
        results: [u64::MAX, !PEER_VALUE],
        result_flags: [0xad7, 0xad7],
        registers: &[],
    },
    OperationCase {
        name: "xchg",
        bytes: &[0x48, 0x87, 0x13],
        source: 1,
        flags: 0xad7,
        results: [1, 1],
        result_flags: [0xad7, 0xad7],
        registers: &[RegisterCase {
            index: 2,
            input: 1,
            results: [0, PEER_VALUE],
        }],
    },
    OperationCase {
        name: "cmpxchg-match",
        bytes: &[0xf0, 0x48, 0x0f, 0xb1, 0x13],
        source: 1,
        flags: 0x202,
        results: [1, PEER_VALUE],
        result_flags: [0x246, 0x287],
        registers: &[RegisterCase {
            index: 0,
            input: 0,
            results: [0, PEER_VALUE],
        }],
    },
    OperationCase {
        name: "cmpxchg-mismatch",
        bytes: &[0xf0, 0x48, 0x0f, 0xb1, 0x13],
        source: 1,
        flags: 0x202,
        results: [0, PEER_VALUE],
        result_flags: [0x202, 0x283],
        registers: &[RegisterCase {
            index: 0,
            input: 2,
            results: [0, PEER_VALUE],
        }],
    },
    OperationCase {
        name: "cmpxchg-becomes-match",
        bytes: &[0xf0, 0x48, 0x0f, 0xb1, 0x13],
        source: 1,
        flags: 0x202,
        results: [0, 1],
        result_flags: [0x206, 0x246],
        registers: &[RegisterCase {
            index: 0,
            input: PEER_VALUE,
            results: [0, PEER_VALUE],
        }],
    },
    OperationCase {
        name: "bts",
        bytes: &[0xf0, 0x48, 0x0f, 0xab, 0x13],
        source: 32,
        flags: 0xad7,
        results: [1 << 32, PEER_VALUE],
        result_flags: [0xad6, 0xad7],
        registers: &[],
    },
    OperationCase {
        name: "btr",
        bytes: &[0xf0, 0x48, 0x0f, 0xb3, 0x13],
        source: 32,
        flags: 0xad7,
        results: [0, PEER_VALUE & !(1 << 32)],
        result_flags: [0xad6, 0xad7],
        registers: &[],
    },
    OperationCase {
        name: "btc",
        bytes: &[0xf0, 0x48, 0x0f, 0xbb, 0x13],
        source: 32,
        flags: 0xad7,
        results: [1 << 32, PEER_VALUE ^ (1 << 32)],
        result_flags: [0xad6, 0xad7],
        registers: &[],
    },
    OperationCase {
        name: "cmpxchg8b-match",
        bytes: &[0xf0, 0x0f, 0xc7, 0x0e],
        source: 0,
        flags: 0xad7,
        results: [1, PEER_VALUE],
        result_flags: [0xad7, 0xa97],
        registers: &[
            RegisterCase {
                index: 0,
                input: 0x1111_1111_0000_0000,
                results: [0x1111_1111_0000_0000, 0],
            },
            RegisterCase {
                index: 2,
                input: 0x2222_2222_0000_0000,
                results: [0x2222_2222_0000_0000, 0x7f],
            },
            RegisterCase {
                index: 3,
                input: 1,
                results: [1, 1],
            },
            RegisterCase {
                index: 1,
                input: 0,
                results: [0, 0],
            },
        ],
    },
    OperationCase {
        name: "cmpxchg8b-becomes-match",
        bytes: &[0xf0, 0x0f, 0xc7, 0x0e],
        source: 0,
        flags: 0xad7,
        results: [0, 1],
        result_flags: [0xa97, 0xad7],
        registers: &[
            RegisterCase {
                index: 0,
                input: 0x1111_1111_0000_0000,
                results: [0, 0x1111_1111_0000_0000],
            },
            RegisterCase {
                index: 2,
                input: 0x2222_2222_0000_007f,
                results: [0, 0x2222_2222_0000_007f],
            },
            RegisterCase {
                index: 3,
                input: 1,
                results: [1, 1],
            },
            RegisterCase {
                index: 1,
                input: 0,
                results: [0, 0],
            },
        ],
    },
];

pub(super) struct Scenario {
    operation: &'static OperationCase,
    pub lse: bool,
    pub offset: u64,
    pub peer_inside: bool,
}

impl Scenario {
    pub fn all() -> Vec<Self> {
        OPERATIONS
            .iter()
            .flat_map(|operation| {
                [false, true].into_iter().flat_map(move |lse| {
                    [0, 1].into_iter().flat_map(move |offset| {
                        [false, true].into_iter().map(move |peer_inside| Self {
                            operation,
                            lse,
                            offset,
                            peer_inside,
                        })
                    })
                })
            })
            .collect()
    }
    pub fn crossing() -> Vec<Self> {
        [false, true]
            .into_iter()
            .flat_map(|lse| {
                [15, 63, 4093].into_iter().map(move |offset| Self {
                    operation: &XADD,
                    lse,
                    offset,
                    peer_inside: true,
                })
            })
            .collect()
    }
    pub fn name(&self) -> String {
        format!(
            "{}-{}-{}-{}",
            self.operation.name, self.lse, self.offset, self.peer_inside
        )
    }
    pub fn slot(&self) -> u64 {
        0x4000 + self.offset
    }
    pub fn bytes(&self) -> &[u8] {
        self.operation.bytes
    }
    pub fn state(&self, fixture: &Fixture) -> Frame {
        let mut state = fixture.state(PC, 0x10000);
        state.gpr[3] = self.slot();
        state.gpr[2] = self.operation.source;
        state.flags = self.operation.flags;
        state.gpr[6] = self.slot();
        for register in self.operation.registers {
            state.gpr[register.index] = register.input;
        }
        state
    }
    pub fn crosses_atomic_range(&self) -> bool {
        (self.slot() & 15) + 8 > 16
    }
    pub fn peer_displacement(&self) -> u8 {
        if self.peer_inside {
            4
        } else {
            15 - (self.slot() & 15) as u8
        }
    }
    pub fn check(&self, before: &Frame, actual: &Frame, before_memory: &[u8], memory: &[u8]) {
        let slot = self.slot() as usize;
        let valid = [false, true].into_iter().any(|peer_first| {
            let index = usize::from(peer_first && self.peer_inside);
            let mut expected = before.clone();
            for register in self.operation.registers {
                expected.gpr[register.index] = register.results[index];
            }
            expected.flags = self.operation.result_flags[index];
            expected.pc = PC + self.bytes().len() as u64;
            expected.exit = ExitKind::Fallthrough.encode(0);
            let stored = self.operation.results[index];
            let final_memory = if peer_first || !self.peer_inside {
                stored
            } else {
                (stored & !PEER_MASK) | PEER_VALUE
            };
            let mut expected_memory = before_memory.to_vec();
            expected_memory[slot..slot + 8].copy_from_slice(&final_memory.to_le_bytes());
            if !self.peer_inside {
                expected_memory[slot + usize::from(self.peer_displacement())] = PEER_BYTE;
            }
            actual == &expected && memory == expected_memory
        });
        let value = u64::from_le_bytes(memory[slot..slot + 8].try_into().unwrap());
        eprintln!(
            "{} source_return={:#x} flags={:#x} final={value:#x}",
            self.name(),
            actual.gpr[2],
            actual.flags
        );
        assert!(
            valid,
            "{} violates both legal atomic orders: {actual:#x?}, memory={value:#x}",
            self.name()
        );
    }
}
