//! SSE计数按完整u64解释；独立逐位模型覆盖边界、别名与高64位噪声。
mod faults;
mod notification;
mod recovery;
mod values;

use super::*;

#[derive(Clone, Copy, Debug)]
enum Direction {
    Left,
    Right,
    Signed,
}

#[derive(Clone, Copy, Debug)]
struct Kind {
    direction: Direction,
    bits: u8,
    bytes: bool,
    opcode: u16,
    immediate: u8,
    group: u8,
}

impl Kind {
    // 编码组和位语义共用同一测试表，计数及输入由各测试显式提供。
    fn all() -> [Self; 10] {
        [
            Self {
                direction: Direction::Left,
                bits: 16,
                bytes: false,
                opcode: 0xf1,
                immediate: 0x71,
                group: 6,
            },
            Self {
                direction: Direction::Left,
                bits: 32,
                bytes: false,
                opcode: 0xf2,
                immediate: 0x72,
                group: 6,
            },
            Self {
                direction: Direction::Left,
                bits: 64,
                bytes: false,
                opcode: 0xf3,
                immediate: 0x73,
                group: 6,
            },
            Self {
                direction: Direction::Right,
                bits: 16,
                bytes: false,
                opcode: 0xd1,
                immediate: 0x71,
                group: 2,
            },
            Self {
                direction: Direction::Right,
                bits: 32,
                bytes: false,
                opcode: 0xd2,
                immediate: 0x72,
                group: 2,
            },
            Self {
                direction: Direction::Right,
                bits: 64,
                bytes: false,
                opcode: 0xd3,
                immediate: 0x73,
                group: 2,
            },
            Self {
                direction: Direction::Signed,
                bits: 16,
                bytes: false,
                opcode: 0xe1,
                immediate: 0x71,
                group: 4,
            },
            Self {
                direction: Direction::Signed,
                bits: 32,
                bytes: false,
                opcode: 0xe2,
                immediate: 0x72,
                group: 4,
            },
            Self {
                direction: Direction::Left,
                bits: 128,
                bytes: true,
                opcode: 0,
                immediate: 0x73,
                group: 7,
            },
            Self {
                direction: Direction::Right,
                bits: 128,
                bytes: true,
                opcode: 0,
                immediate: 0x73,
                group: 3,
            },
        ]
    }

    fn result(self, source: [u8; 16], count: u64) -> [u8; 16] {
        let count = u128::from(count) * if self.bytes { 8 } else { 1 };
        let bits = usize::from(self.bits);
        let mut result = [0; 16];
        for base in (0..128).step_by(bits) {
            for bit in 0..bits {
                let from = match self.direction {
                    Direction::Left => {
                        if count <= bit as u128 {
                            Some(bit - count as usize)
                        } else {
                            None
                        }
                    }
                    Direction::Right => {
                        if (bit as u128) + count < bits as u128 {
                            Some(bit + count as usize)
                        } else {
                            None
                        }
                    }
                    Direction::Signed => {
                        Some(((bit as u128) + count).min(bits as u128 - 1) as usize)
                    }
                };
                if let Some(from) = from {
                    let from = base + from;
                    result[(base + bit) / 8] |=
                        ((source[from / 8] >> (from % 8)) & 1) << ((base + bit) % 8);
                }
            }
        }
        result
    }
}

#[derive(Clone, Copy, Debug)]
enum Count {
    Immediate(u8),
    Register(u8),
    Memory,
}

#[derive(Clone, Copy, Debug)]
struct Case {
    kind: Kind,
    destination: u8,
    count: Count,
}

impl Case {
    fn bytes(self) -> Vec<u8> {
        match self.count {
            Count::Immediate(count) => {
                let mut bytes = vec![0x66];
                if self.destination >= 8 {
                    bytes.push(0x41);
                }
                bytes.extend([
                    0x0f,
                    self.kind.immediate,
                    0xc0 | (self.kind.group << 3) | (self.destination & 7),
                    count,
                ]);
                bytes
            }
            Count::Register(source) => encoding(
                Some(0x66),
                self.kind.opcode,
                self.destination,
                source,
                false,
                false,
            ),
            Count::Memory => encoding(
                Some(0x66),
                self.kind.opcode,
                self.destination,
                3,
                true,
                false,
            ),
        }
    }

    fn input(self, fixture: &mut Fixture, count: u64, high: u64) -> Frame {
        let mut before = state(fixture);
        before.fpsr = 0x81;
        let mut operand = [0; 16];
        operand[..8].copy_from_slice(&count.to_le_bytes());
        operand[8..].copy_from_slice(&high.to_le_bytes());
        match self.count {
            Count::Register(source) => before.q[source as usize] = operand,
            Count::Memory => fixture.write_bytes(SLOT as usize, &operand),
            Count::Immediate(_) => {}
        }
        before
    }

    fn result(self, before: &Frame, count: u64) -> Frame {
        let count = if let Count::Immediate(value) = self.count {
            u64::from(value)
        } else {
            count
        };
        let mut after = finish(before, self.bytes().len());
        after.q[self.destination as usize] =
            self.kind.result(before.q[self.destination as usize], count);
        after
    }

    fn counts(self) -> Vec<u64> {
        let limit = if self.kind.bytes {
            16
        } else {
            u64::from(self.kind.bits)
        };
        vec![
            0,
            1,
            limit - 1,
            limit,
            limit + 1,
            63,
            64,
            65,
            127,
            128,
            255,
            256,
            257,
            1 << 32,
            1 << 63,
            u64::MAX,
        ]
    }
}
