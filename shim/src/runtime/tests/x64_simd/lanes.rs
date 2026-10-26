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
}

impl Group {
    fn prefix(self) -> u8 {
        match self {
            Self::Dwords => 0x66,
            Self::LowWords => 0xf2,
            Self::HighWords => 0xf3,
        }
    }

    fn apply(self, source: [u8; 16], control: u8) -> [u8; 16] {
        let (size, start) = match self {
            Self::Dwords => (4, 0),
            Self::LowWords => (2, 0),
            Self::HighWords => (2, 8),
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
                let mut bytes = encoding(
                    Some(group.prefix()),
                    0x70,
                    destination,
                    other,
                    memory,
                    false,
                );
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
                after.q[destination as usize] = group.apply(source, control);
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
        for group in [Group::Dwords, Group::LowWords, Group::HighWords] {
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
