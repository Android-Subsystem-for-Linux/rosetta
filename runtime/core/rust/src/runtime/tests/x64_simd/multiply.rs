//! 乘积预期用i128数学整数、除法与取模定义，不复用生产乘法恢复器。
mod recovery;

use super::recovery::{Effect, Probe};
use super::*;
use crate::runtime::tests::{x64_flags::cases::CONDITIONS, x64_integer::Alu};
use cases::Kind;

#[derive(Clone, Copy, Debug)]
pub(super) enum Product {
    Low(u8),
    High { signed: bool },
    Even { signed: bool },
    Pairs,
    RoundedHigh,
    UnsignedSignedPairs,
}

impl Product {
    fn input_bits(self) -> u8 {
        match self {
            Self::Low(bits) => bits,
            Self::Even { .. } => 32,
            Self::High { .. } | Self::Pairs | Self::RoundedHigh | Self::UnsignedSignedPairs => 16,
        }
    }

    pub(super) fn apply(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        if let Self::RoundedHigh = self {
            return Self::rounded_high(left, right);
        }
        if let Self::UnsignedSignedPairs = self {
            return Self::unsigned_signed_pairs(left, right);
        }
        let input = usize::from(self.input_bits() / 8);
        let output = match self {
            Self::Low(_) | Self::High { .. } | Self::RoundedHigh | Self::UnsignedSignedPairs => {
                input
            }
            Self::Even { .. } | Self::Pairs => input * 2,
        };
        let signed = matches!(
            self,
            Self::High { signed: true } | Self::Even { signed: true } | Self::Pairs
        );
        let step = if matches!(self, Self::Even { .. } | Self::Pairs) {
            2
        } else {
            1
        };
        let terms = if matches!(self, Self::Pairs) { 2 } else { 1 };
        let read = |value: [u8; 16], lane: usize| {
            let raw = (0..input).fold(0i128, |n, byte| {
                n + (i128::from(value[lane * input + byte]) << (8 * byte))
            });
            let modulus = 1i128 << (input * 8);
            if signed && raw >= modulus / 2 {
                raw - modulus
            } else {
                raw
            }
        };
        let mut result = [0; 16];
        for lane in 0..16 / output {
            let mut value: i128 = (0..terms)
                .map(|term| read(left, lane * step + term) * read(right, lane * step + term))
                .sum();
            if matches!(self, Self::High { .. }) {
                value = value.div_euclid(65536);
            }
            value = value.rem_euclid(1i128 << (8 * output));
            for byte in 0..output {
                result[lane * output + byte] = (value >> (8 * byte)) as u8;
            }
        }
        result
    }

    fn rounded_high(left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let mut result = [0; 16];
        for lane in 0..8 {
            let read = |value: &[u8; 16]| {
                i128::from(i16::from_le_bytes([value[lane * 2], value[lane * 2 + 1]]))
            };
            let value = ((read(&left) * read(&right) + 0x4000) >> 15).rem_euclid(65536);
            result[lane * 2..lane * 2 + 2].copy_from_slice(&(value as u16).to_le_bytes());
        }
        result
    }

    fn unsigned_signed_pairs(left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let mut result = [0; 16];
        for lane in 0..8 {
            let product = |index| i128::from(left[index]) * i128::from(right[index] as i8);
            let value = (product(lane * 2) + product(lane * 2 + 1))
                .clamp(i128::from(i16::MIN), i128::from(i16::MAX))
                .rem_euclid(65536);
            result[lane * 2..lane * 2 + 2].copy_from_slice(&(value as u16).to_le_bytes());
        }
        result
    }

    fn input(self, rotation: usize) -> [u8; 16] {
        let values: &[u32] = if self.input_bits() == 16 {
            &[0, 1, 0x7fff, 0x8000, 0xffff, 0x8001, 0x5555, 0xaaaa]
        } else {
            &[
                0,
                1,
                0x7fff_ffff,
                0x8000_0000,
                0xffff_ffff,
                0x8000_0001,
                0x5555_5555,
                0xaaaa_aaaa,
            ]
        };
        let bytes = usize::from(self.input_bits() / 8);
        core::array::from_fn(|i| {
            values[(i / bytes + rotation) % values.len()].to_le_bytes()[i % bytes]
        })
    }
}

impl OperationCase {
    pub(super) fn products() -> [Self; 9] {
        [
            (0xd5, Product::Low(16)),
            (0x3840, Product::Low(32)),
            (0xe5, Product::High { signed: true }),
            (0xe4, Product::High { signed: false }),
            (0x3828, Product::Even { signed: true }),
            (0xf4, Product::Even { signed: false }),
            (0xf5, Product::Pairs),
            (0x380b, Product::RoundedHigh),
            (0x3804, Product::UnsignedSignedPairs),
        ]
        .map(|(opcode, product)| Self {
            prefix: Some(0x66),
            opcode,
            kind: Kind::Multiply(product),
        })
    }
}

impl Probe {
    pub(super) fn products() -> [Self; 9] {
        let cases: [(&str, &[u8], Product); 9] = [
            ("pmullw-memory", &[0x66, 0x0f, 0xd5, 0x13], Product::Low(16)),
            (
                "pmulld-memory",
                &[0x66, 0x0f, 0x38, 0x40, 0x13],
                Product::Low(32),
            ),
            (
                "pmulhw-memory",
                &[0x66, 0x0f, 0xe5, 0x13],
                Product::High { signed: true },
            ),
            (
                "pmulhuw-memory",
                &[0x66, 0x0f, 0xe4, 0x13],
                Product::High { signed: false },
            ),
            (
                "pmuldq-memory",
                &[0x66, 0x0f, 0x38, 0x28, 0x13],
                Product::Even { signed: true },
            ),
            (
                "pmuludq-memory",
                &[0x66, 0x0f, 0xf4, 0x13],
                Product::Even { signed: false },
            ),
            ("pmaddwd-memory", &[0x66, 0x0f, 0xf5, 0x13], Product::Pairs),
            (
                "pmulhrsw-memory",
                &[0x66, 0x0f, 0x38, 0x0b, 0x13],
                Product::RoundedHigh,
            ),
            (
                "pmaddubsw-memory",
                &[0x66, 0x0f, 0x38, 0x04, 0x13],
                Product::UnsignedSignedPairs,
            ),
        ];
        cases.map(|(name, bytes, kind)| Self {
            name,
            bytes,
            width: 16,
            aligned: true,
            effect: Effect::Binary(Kind::Multiply(kind)),
        })
    }
}

#[test]
fn products_preserve_signedness_lane_selection_wrapping_and_complete_frame() {
    let mut fixture = Fixture::new(CAPACITY);
    for case in OperationCase::products() {
        let Kind::Multiply(product) = case.kind else {
            unreachable!()
        };
        for destination in [0, 8, 15] {
            for (source, memory) in [
                (destination, false),
                ((destination + 5) % 16, false),
                (3, true),
            ] {
                let bytes = encoding(case.prefix, case.opcode, destination, source, memory, false);
                let code = fixture.code(PC, &bytes);
                for a in 0..8 {
                    for b in 0..8 {
                        let mut before = state(&fixture);
                        before.fpsr = 0x0800_0081;
                        before.q[destination as usize] = product.input(a);
                        let right = if memory {
                            let right = product.input(b);
                            fixture.write_bytes(SLOT as usize, &right);
                            right
                        } else {
                            before.q[source as usize] = product.input(b);
                            before.q[source as usize]
                        };
                        let mut expected = finish(&before, bytes.len());
                        expected.q[destination as usize] =
                            product.apply(before.q[destination as usize], right);
                        let contents = fixture.bytes();
                        let mut actual = before;
                        assert_eq!(
                            fixture.execute(&code, &mut actual),
                            Stop::Boundary(ExitKind::Fallthrough)
                        );
                        assert_eq!(
                            actual, expected,
                            "{case:?} dst={destination} src={source} memory={memory} a={a} b={b}"
                        );
                        assert_eq!(fixture.bytes(), contents);
                    }
                }
            }
        }
    }
}

#[test]
fn adjacent_minimum_signed_words_wrap_the_pair_sum_without_saturation() {
    let mut fixture = Fixture::new(CAPACITY);
    let code = fixture.code(PC, &[0x66, 0x0f, 0xf5, 0xc0]);
    let mut before = state(&fixture);
    before.fpsr = 0x0800_0081;
    before.q[0] = core::array::from_fn(|i| if i % 2 == 0 { 0 } else { 0x80 });
    let mut expected = finish(&before, 4);
    expected.q[0] = core::array::from_fn(|i| if i % 4 == 3 { 0x80 } else { 0 });
    let mut actual = before;
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(actual, expected);
}

#[test]
fn product_preserves_every_fast_condition_from_preceding_integer_arithmetic() {
    let mut fixture = Fixture::new(CAPACITY);
    for operation in OperationCase::products() {
        for memory in [false, true] {
            for condition in CONDITIONS {
                let mut bytes = vec![0x48, 0x01, 0xd0];
                bytes.extend(encoding(
                    operation.prefix,
                    operation.opcode,
                    2,
                    3,
                    memory,
                    false,
                ));
                bytes.extend([condition.opcode, 0x10]);
                let code = fixture.code(PC, &bytes);
                for (left, right) in [(0, 0), (u64::MAX, 1), (0x7fff_ffff_ffff_ffff, 1), (3, 1)] {
                    let mut before = state(&fixture);
                    before.gpr[0] = left;
                    before.gpr[2] = right;
                    before.fpsr = 0x81;
                    let vector_right = before.q[3];
                    fixture.write_bytes(SLOT as usize, &vector_right);
                    let (value, flags) = Alu::Add.outcome(64, left, right, before.flags);
                    let mut expected = finish(&before, bytes.len());
                    expected.gpr[0] = value;
                    expected.flags = flags;
                    expected.q[2] = operation.kind.apply(before.q[2], vector_right);
                    let taken = (condition.predicate)(flags);
                    let kind = if taken {
                        ExitKind::Jump
                    } else {
                        ExitKind::Fallthrough
                    };
                    expected.pc += if taken { 16 } else { 0 };
                    expected.exit = kind.encode(if taken { 2 } else { 0 });
                    let mut actual = before;
                    assert_eq!(fixture.execute(&code, &mut actual), Stop::Boundary(kind));
                    assert_eq!(
                        actual, expected,
                        "{operation:?} memory={memory} {}",
                        condition.name
                    );
                }
            }
        }
    }
}
