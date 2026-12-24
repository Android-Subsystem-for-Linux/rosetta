#[derive(Clone, Copy)]
pub(in crate::runtime::tests) struct Condition {
    pub name: &'static str,
    pub opcode: u8,
    pub predicate: fn(u64) -> bool,
}

const CF: u64 = 1;
const PF: u64 = 1 << 2;
const ZF: u64 = 1 << 6;
const SF: u64 = 1 << 7;
const OF: u64 = 1 << 11;

pub(in crate::runtime::tests) const CONDITIONS: [Condition; 16] = [
    Condition {
        name: "O",
        opcode: 0x70,
        predicate: |f| f & OF != 0,
    },
    Condition {
        name: "NO",
        opcode: 0x71,
        predicate: |f| f & OF == 0,
    },
    Condition {
        name: "B",
        opcode: 0x72,
        predicate: |f| f & CF != 0,
    },
    Condition {
        name: "AE",
        opcode: 0x73,
        predicate: |f| f & CF == 0,
    },
    Condition {
        name: "Z",
        opcode: 0x74,
        predicate: |f| f & ZF != 0,
    },
    Condition {
        name: "NZ",
        opcode: 0x75,
        predicate: |f| f & ZF == 0,
    },
    Condition {
        name: "BE",
        opcode: 0x76,
        predicate: |f| f & (CF | ZF) != 0,
    },
    Condition {
        name: "A",
        opcode: 0x77,
        predicate: |f| f & (CF | ZF) == 0,
    },
    Condition {
        name: "S",
        opcode: 0x78,
        predicate: |f| f & SF != 0,
    },
    Condition {
        name: "NS",
        opcode: 0x79,
        predicate: |f| f & SF == 0,
    },
    Condition {
        name: "P",
        opcode: 0x7a,
        predicate: |f| f & PF != 0,
    },
    Condition {
        name: "NP",
        opcode: 0x7b,
        predicate: |f| f & PF == 0,
    },
    Condition {
        name: "L",
        opcode: 0x7c,
        predicate: |f| (f & SF != 0) != (f & OF != 0),
    },
    Condition {
        name: "GE",
        opcode: 0x7d,
        predicate: |f| (f & SF != 0) == (f & OF != 0),
    },
    Condition {
        name: "LE",
        opcode: 0x7e,
        predicate: |f| f & ZF != 0 || (f & SF != 0) != (f & OF != 0),
    },
    Condition {
        name: "G",
        opcode: 0x7f,
        predicate: |f| f & ZF == 0 && (f & SF != 0) == (f & OF != 0),
    },
];

pub(super) fn status(combination: u64) -> u64 {
    [CF, PF, ZF, SF, OF]
        .into_iter()
        .enumerate()
        .fold(0, |flags, (index, flag)| {
            flags
                | if combination & (1 << index) != 0 {
                    flag
                } else {
                    0
                }
        })
}

#[derive(Clone, Copy)]
pub(super) struct DeferredCase {
    pub name: &'static str,
    pub record: [u64; 4],
    pub flags: u64,
    pub opcode: u8,
}

impl DeferredCase {
    pub fn prefix(self, merge: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        let opcode = match self.record[3] >> 3 {
            0 => self.opcode & !1,
            1 => {
                bytes.push(0x66);
                self.opcode
            }
            2 => self.opcode,
            3 => {
                bytes.push(0x48);
                self.opcode
            }
            width => panic!("invalid deferred case width {width}"),
        };
        bytes.extend([opcode, 0xd8]);
        if merge {
            bytes.extend([0xeb, 0]);
        }
        bytes
    }
}

pub(super) const DEFERRED: [DeferredCase; 34] = [
    DeferredCase {
        name: "add8 carry and zero",
        record: [0xff, 1, 0, 1],
        flags: 0x55,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add16 carry and zero",
        record: [0xffff, 1, 0, 9],
        flags: 0x55,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add8 signed overflow",
        record: [0x7f, 1, 0x80, 1],
        flags: 0x890,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add16 signed overflow",
        record: [0x7fff, 1, 0x8000, 9],
        flags: 0x894,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add8 negative carry and overflow",
        record: [0x80, 0x80, 0, 1],
        flags: 0x845,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add16 negative carry and overflow",
        record: [0x8000, 0x8000, 0, 9],
        flags: 0x845,
        opcode: 0x01,
    },
    DeferredCase {
        name: "sub8 borrow",
        record: [0, 1, 0xff, 2],
        flags: 0x95,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub16 borrow",
        record: [0, 1, 0xffff, 10],
        flags: 0x95,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub8 signed overflow",
        record: [0x80, 1, 0x7f, 2],
        flags: 0x810,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub16 signed overflow",
        record: [0x8000, 1, 0x7fff, 10],
        flags: 0x814,
        opcode: 0x29,
    },
    DeferredCase {
        name: "and8 zero",
        record: [1, 2, 0, 3],
        flags: 0x44,
        opcode: 0x21,
    },
    DeferredCase {
        name: "and16 negative",
        record: [0xffff, 0x8000, 0x8000, 11],
        flags: 0x84,
        opcode: 0x21,
    },
    DeferredCase {
        name: "or8 negative",
        record: [0x80, 1, 0x81, 4],
        flags: 0x84,
        opcode: 0x09,
    },
    DeferredCase {
        name: "or16 zero",
        record: [0, 0, 0, 12],
        flags: 0x44,
        opcode: 0x09,
    },
    DeferredCase {
        name: "xor8 even parity and negative",
        record: [0xaa, 0x55, 0xff, 5],
        flags: 0x84,
        opcode: 0x31,
    },
    DeferredCase {
        name: "xor16 negative",
        record: [0x8000, 1, 0x8001, 13],
        flags: 0x80,
        opcode: 0x31,
    },
    DeferredCase {
        name: "add32 carry and zero",
        record: [0xffff_ffff, 1, 0, 17],
        flags: 0x55,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add64 carry and zero",
        record: [u64::MAX, 1, 0, 25],
        flags: 0x55,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add32 signed overflow",
        record: [0x7fff_ffff, 1, 0x8000_0000, 17],
        flags: 0x894,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add64 signed overflow",
        record: [0x7fff_ffff_ffff_ffff, 1, 0x8000_0000_0000_0000, 25],
        flags: 0x894,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add32 ordinary",
        record: [1, 1, 2, 17],
        flags: 0,
        opcode: 0x01,
    },
    DeferredCase {
        name: "add64 carry without zero",
        record: [u64::MAX, 2, 1, 25],
        flags: 0x11,
        opcode: 0x01,
    },
    DeferredCase {
        name: "sub32 borrow",
        record: [0, 1, 0xffff_ffff, 18],
        flags: 0x95,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub64 borrow",
        record: [0, 1, u64::MAX, 26],
        flags: 0x95,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub32 signed overflow",
        record: [0x8000_0000, 1, 0x7fff_ffff, 18],
        flags: 0x814,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub64 signed overflow",
        record: [0x8000_0000_0000_0000, 1, 0x7fff_ffff_ffff_ffff, 26],
        flags: 0x814,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub32 equal",
        record: [7, 7, 0, 18],
        flags: 0x44,
        opcode: 0x29,
    },
    DeferredCase {
        name: "sub64 positive",
        record: [7, 6, 1, 26],
        flags: 0,
        opcode: 0x29,
    },
    DeferredCase {
        name: "and32 zero",
        record: [1, 2, 0, 19],
        flags: 0x44,
        opcode: 0x21,
    },
    DeferredCase {
        name: "and64 negative",
        record: [u64::MAX, 0x8000_0000_0000_0000, 0x8000_0000_0000_0000, 27],
        flags: 0x84,
        opcode: 0x21,
    },
    DeferredCase {
        name: "or32 negative",
        record: [0x8000_0000, 1, 0x8000_0001, 20],
        flags: 0x80,
        opcode: 0x09,
    },
    DeferredCase {
        name: "or64 zero",
        record: [0, 0, 0, 28],
        flags: 0x44,
        opcode: 0x09,
    },
    DeferredCase {
        name: "xor32 even parity",
        record: [0xaa, 0x55, 0xff, 21],
        flags: 4,
        opcode: 0x31,
    },
    DeferredCase {
        name: "xor64 negative",
        record: [0x8000_0000_0000_0000, 1, 0x8000_0000_0000_0001, 29],
        flags: 0x80,
        opcode: 0x31,
    },
];
