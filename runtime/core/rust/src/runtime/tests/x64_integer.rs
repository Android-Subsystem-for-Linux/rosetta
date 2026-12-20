//! 设备整数测试的独立数学预期与编码；不调用生产标志求值器。
use super::Frame;

const STATUS: u64 = 0x8d5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Lane {
    pub register: u8,
    pub high: bool,
}

impl Lane {
    pub const fn low(register: u8) -> Self {
        Self {
            register,
            high: false,
        }
    }
    pub const fn high(register: u8) -> Self {
        Self {
            register,
            high: true,
        }
    }

    pub fn read(self, frame: &Frame, bits: u8) -> u64 {
        let original = frame.gpr[self.register as usize].to_le_bytes();
        let mut value = [0; 8];
        let first = usize::from(self.high);
        let length = bits as usize / 8;
        value[..length].copy_from_slice(&original[first..first + length]);
        u64::from_le_bytes(value)
    }

    pub fn write(self, frame: &mut Frame, bits: u8, value: u64) {
        let value = value.to_le_bytes();
        let mut original = if bits == 32 {
            [0; 8]
        } else {
            frame.gpr[self.register as usize].to_le_bytes()
        };
        let first = usize::from(self.high);
        let length = bits as usize / 8;
        original[first..first + length].copy_from_slice(&value[..length]);
        frame.gpr[self.register as usize] = u64::from_le_bytes(original);
    }

    pub fn encoded(self) -> u8 {
        if self.high {
            assert!(self.register < 4);
            self.register + 4
        } else {
            self.register & 7
        }
    }

    pub fn prefixes(bits: u8, register: Self, memory: Self) -> Vec<u8> {
        let mut bytes = Vec::new();
        if bits == 16 {
            bytes.push(0x66);
        }
        let rex = 0x40
            | if bits == 64 { 8 } else { 0 }
            | if register.register >= 8 { 4 } else { 0 }
            | if memory.register >= 8 { 1 } else { 0 };
        let byte_rex = bits == 8
            && [register, memory]
                .iter()
                .any(|r| !r.high && r.register >= 4);
        if rex != 0x40 || byte_rex {
            assert!(
                !register.high && !memory.high,
                "high byte has no REX encoding"
            );
            bytes.push(rex);
        }
        bytes
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Alu {
    Add,
    Sub,
    Compare,
    And,
    Or,
    Xor,
    Test,
}

pub(super) const OPERATIONS: [Alu; 7] = [
    Alu::Add,
    Alu::Sub,
    Alu::Compare,
    Alu::And,
    Alu::Or,
    Alu::Xor,
    Alu::Test,
];

impl Alu {
    pub fn writes(self) -> bool {
        !matches!(self, Self::Compare | Self::Test)
    }
    pub fn undefined_flags(self) -> u64 {
        if matches!(self, Self::And | Self::Or | Self::Xor | Self::Test) {
            16
        } else {
            0
        }
    }

    pub fn registers(self, bits: u8, destination: Lane, source: Lane, reverse: bool) -> Vec<u8> {
        let (register, memory) = if reverse {
            (destination, source)
        } else {
            (source, destination)
        };
        let mut bytes = Lane::prefixes(bits, register, memory);
        let opcode = match self {
            Self::Add => 0x00,
            Self::Sub => 0x28,
            Self::Compare => 0x38,
            Self::And => 0x20,
            Self::Or => 0x08,
            Self::Xor => 0x30,
            Self::Test => 0x84,
        };
        bytes.push(
            opcode
                + u8::from(bits != 8)
                + if reverse && !matches!(self, Self::Test) {
                    2
                } else {
                    0
                },
        );
        bytes.push(0xc0 | (register.encoded() << 3) | memory.encoded());
        bytes
    }

    pub fn immediate(
        self,
        bits: u8,
        destination: Lane,
        value: u32,
        short: bool,
        accumulator: bool,
    ) -> Vec<u8> {
        let group = match self {
            Self::Add => 0,
            Self::Sub => 5,
            Self::Compare => 7,
            Self::And => 4,
            Self::Or => 1,
            Self::Xor => 6,
            Self::Test => 0,
        };
        let mut bytes = Lane::prefixes(bits, Lane::low(0), destination);
        if accumulator {
            assert_eq!(destination, Lane::low(0));
            bytes.push(
                match self {
                    Self::Add => 0x04,
                    Self::Sub => 0x2c,
                    Self::Compare => 0x3c,
                    Self::And => 0x24,
                    Self::Or => 0x0c,
                    Self::Xor => 0x34,
                    Self::Test => 0xa8,
                } + u8::from(bits != 8),
            );
        } else {
            bytes.push(if matches!(self, Self::Test) {
                if bits == 8 { 0xf6 } else { 0xf7 }
            } else if bits == 8 {
                0x80
            } else if short {
                0x83
            } else {
                0x81
            });
            bytes.push(0xc0 | (group << 3) | destination.encoded());
        }
        if bits == 8 || short {
            bytes.push(value as u8);
        } else if bits == 16 {
            bytes.extend((value as u16).to_le_bytes());
        } else {
            bytes.extend(value.to_le_bytes());
        }
        bytes
    }

    pub fn memory_register(self, bits: u8, register: Lane, register_left: bool) -> Vec<u8> {
        let base = Lane::low(3);
        let (left, right) = if register_left {
            (register, base)
        } else {
            (base, register)
        };
        let mut bytes = self.registers(bits, left, right, register_left);
        *bytes.last_mut().unwrap() &= 0x3f;
        bytes
    }

    pub fn memory_immediate(self, bits: u8, value: u32, short: bool) -> Vec<u8> {
        let mut bytes = self.immediate(bits, Lane::low(3), value, short, false);
        let immediate_bytes = if bits == 8 || short {
            1
        } else if bits == 16 {
            2
        } else {
            4
        };
        let modrm = bytes.len() - immediate_bytes - 1;
        bytes[modrm] &= 0x3f;
        bytes
    }

    pub fn outcome(self, bits: u8, left: u64, right: u64, flags: u64) -> (u64, u64) {
        let modulus = 1i128 << bits;
        let half = modulus / 2;
        let (a, b) = (
            i128::from(left) & (modulus - 1),
            i128::from(right) & (modulus - 1),
        );
        let signed = |v: i128| if v >= half { v - modulus } else { v };
        let (value, carry, overflow, auxiliary) = match self {
            Self::Add => {
                let unsigned = a + b;
                let signed = signed(a) + signed(b);
                (
                    unsigned.rem_euclid(modulus),
                    unsigned >= modulus,
                    !(-half..half).contains(&signed),
                    (a % 16 + b % 16) >= 16,
                )
            }
            Self::Sub | Self::Compare => {
                let unsigned = a - b;
                let signed = signed(a) - signed(b);
                (
                    unsigned.rem_euclid(modulus),
                    unsigned < 0,
                    !(-half..half).contains(&signed),
                    a % 16 < b % 16,
                )
            }
            Self::And | Self::Test => (a & b, false, false, false),
            Self::Or => (a | b, false, false, false),
            Self::Xor => (a ^ b, false, false, false),
        };
        let parity = (0..8).filter(|bit| value & (1 << bit) != 0).count() % 2 == 0;
        let status = u64::from(carry)
            | (u64::from(parity) << 2)
            | (u64::from(auxiliary) << 4)
            | (u64::from(value == 0) << 6)
            | (u64::from(value >= half) << 7)
            | (u64::from(overflow) << 11);
        (value as u64, (flags & !STATUS) | status)
    }
}

pub(super) fn values(bits: u8) -> Vec<(&'static str, u64, u64)> {
    let sign = 1u64 << (bits - 1);
    let mask = u64::MAX >> (64 - bits);
    vec![
        ("zero", 0, 0),
        ("one", 1, 1),
        ("carry-zero", mask, 1),
        ("carry-nonzero", mask, 2),
        ("positive-overflow", sign - 1, 1),
        ("negative-overflow", sign, 1),
        ("borrow", 0, 1),
        ("nibble-carry", 15, 1),
        ("nibble-borrow", 16, 1),
        ("equal", 7, 7),
        ("mixed-parity", 0xaa, 0x55),
    ]
}
