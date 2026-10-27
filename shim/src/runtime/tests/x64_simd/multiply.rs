//! 乘积预期用i128数学整数、除法与取模定义，不复用生产乘法恢复器。
mod conditions;
mod dot;
mod notification;
mod recovery;

use super::recovery::{Effect, Probe};
use super::*;
use cases::Kind;

#[derive(Clone, Copy, Debug)]
pub(super) enum Product {
    Low(u8),
    High { signed: bool },
    Even { signed: bool },
    Pairs,
}

impl Product {
    fn input_bits(self) -> u8 {
        match self {
            Self::Low(bits) => bits,
            Self::Even { .. } => 32,
            Self::High { .. } | Self::Pairs => 16,
        }
    }

    pub(super) fn apply(self, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
        let input = usize::from(self.input_bits() / 8);
        let output = match self {
            Self::Low(_) | Self::High { .. } => input,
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
    pub(super) fn products() -> [Self; 7] {
        [
            (0xd5, Product::Low(16)),
            (0x3840, Product::Low(32)),
            (0xe5, Product::High { signed: true }),
            (0xe4, Product::High { signed: false }),
            (0x3828, Product::Even { signed: true }),
            (0xf4, Product::Even { signed: false }),
            (0xf5, Product::Pairs),
        ]
        .map(|(opcode, product)| Self {
            prefix: Some(0x66),
            opcode,
            kind: Kind::Multiply(product),
        })
    }
}

impl Probe {
    pub(super) fn products() -> [Self; 7] {
        let cases: [(&str, &[u8], Product); 7] = [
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
                        before.fpsr = 0x81;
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
    before.fpsr = 0x81;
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
