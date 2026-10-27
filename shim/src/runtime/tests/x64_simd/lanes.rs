//! 掩码与立即数重排的独立语义；恢复测试复用相同输入，不调用生产求值器。
mod cost;
mod notification;
mod recovery;
mod values;

use super::*;

#[derive(Clone, Copy, Debug)]
enum Group {
    Dwords,
    LowWords,
    HighWords,
    PackedSingles,
    PackedDoubles,
}

impl Group {
    const ALL: [Self; 5] = [
        Self::Dwords,
        Self::LowWords,
        Self::HighWords,
        Self::PackedSingles,
        Self::PackedDoubles,
    ];

    fn encoding(self) -> (Option<u8>, u16) {
        match self {
            Self::Dwords => (Some(0x66), 0x70),
            Self::LowWords => (Some(0xf2), 0x70),
            Self::HighWords => (Some(0xf3), 0x70),
            Self::PackedSingles => (None, 0xc6),
            Self::PackedDoubles => (Some(0x66), 0xc6),
        }
    }

    fn apply(self, destination: [u8; 16], source: [u8; 16], control: u8) -> [u8; 16] {
        if matches!(self, Self::PackedSingles | Self::PackedDoubles) {
            let (size, lanes, bits) = if matches!(self, Self::PackedSingles) {
                (4, 4, 2)
            } else {
                (8, 2, 1)
            };
            let mut result = [0; 16];
            for lane in 0..lanes {
                let input = if lane < lanes / 2 {
                    &destination
                } else {
                    &source
                };
                let from = usize::from((control >> (lane * bits)) & ((1 << bits) - 1));
                result[lane * size..(lane + 1) * size]
                    .copy_from_slice(&input[from * size..(from + 1) * size]);
            }
            return result;
        }
        let (size, start) = match self {
            Self::Dwords => (4, 0),
            Self::LowWords => (2, 0),
            Self::HighWords => (2, 8),
            Self::PackedSingles | Self::PackedDoubles => unreachable!("packed lanes handled above"),
        };
        let choices: Vec<_> = source[start..start + 4 * size].chunks_exact(size).collect();
        let selected: Vec<_> = (0..4)
            .flat_map(|i| {
                choices[usize::from((control >> (i * 2)) & 3)]
                    .iter()
                    .copied()
            })
            .collect();
        let mut result = source;
        result[start..start + 4 * size].copy_from_slice(&selected);
        result
    }
}

#[derive(Clone, Copy, Debug)]
enum Input {
    Register(u8),
    Memory,
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Mask {
        bits: u8,
        destination: u8,
        source: u8,
    },
    Shuffle {
        group: Group,
        control: u8,
        destination: u8,
        source: Input,
    },
}

impl Case {
    fn bytes(self) -> Vec<u8> {
        match self {
            Self::Mask {
                bits,
                destination,
                source,
            } => {
                let (prefix, opcode) = match bits {
                    8 => (Some(0x66), 0xd7),
                    32 => (None, 0x50),
                    64 => (Some(0x66), 0x50),
                    _ => unreachable!("mask lane width"),
                };
                encoding(prefix, opcode, destination, source, false, false)
            }
            Self::Shuffle {
                group,
                control,
                destination,
                source,
            } => {
                let (other, memory) = match source {
                    Input::Register(index) => (index, false),
                    Input::Memory => (3, true),
                };
                let (prefix, opcode) = group.encoding();
                let mut bytes = encoding(prefix, opcode, destination, other, memory, false);
                bytes.push(control);
                bytes
            }
        }
    }

    fn apply(self, before: &Frame, memory: [u8; 16]) -> Frame {
        let mut after = finish(before, self.bytes().len());
        match self {
            Self::Mask {
                bits,
                destination,
                source,
            } => {
                let bytes = usize::from(bits / 8);
                let mask = before.q[source as usize]
                    .chunks_exact(bytes)
                    .enumerate()
                    .fold(0u64, |value, (index, lane)| {
                        value | (u64::from(lane[bytes - 1] >= 128) << index)
                    });
                after.gpr[destination as usize] = mask;
            }
            Self::Shuffle {
                group,
                control,
                destination,
                source,
            } => {
                let source = match source {
                    Input::Register(index) => before.q[index as usize],
                    Input::Memory => memory,
                };
                after.q[destination as usize] =
                    group.apply(before.q[destination as usize], source, control);
            }
        }
        after
    }

    fn memory(self) -> bool {
        matches!(
            self,
            Self::Shuffle {
                source: Input::Memory,
                ..
            }
        )
    }

    fn probes() -> Vec<Self> {
        let mut cases = vec![
            Self::Mask {
                bits: 8,
                destination: 4,
                source: 3,
            },
            Self::Mask {
                bits: 32,
                destination: 15,
                source: 3,
            },
            Self::Mask {
                bits: 64,
                destination: 0,
                source: 3,
            },
        ];
        for group in Group::ALL {
            for source in [Input::Register(3), Input::Register(7), Input::Memory] {
                cases.push(Self::Shuffle {
                    group,
                    control: 0x1b,
                    destination: 3,
                    source,
                });
            }
        }
        cases
    }
}
