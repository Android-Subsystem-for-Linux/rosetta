use super::*;
use crate::ir::Width;
use cases::Kind;

#[derive(Clone, Copy, Debug)]
pub(super) enum Effect {
    Load,
    Store,
    Binary(Kind),
    Reciprocal,
    InsertGeneral { width: Width, lane: u8 },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Probe {
    pub name: &'static str,
    pub bytes: &'static [u8],
    pub width: usize,
    pub aligned: bool,
    pub effect: Effect,
}

pub(super) struct Snapshot {
    pub trace: Vec<Frame>,
    pub after: Frame,
    pub memory: Vec<u8>,
    pub after_memory: Vec<u8>,
}

impl Probe {
    // 编码、宽度与数学效果绑定在同一用例表，供真实故障和逐词通知共同使用。
    pub fn all() -> impl Iterator<Item = Self> {
        [
            Self {
                name: "pcmpeqb-memory",
                bytes: &[0x66, 0x0f, 0x74, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Equal(8)),
            },
            Self {
                name: "pcmpgtq-memory",
                bytes: &[0x66, 0x0f, 0x38, 0x37, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Greater(64)),
            },
            Self {
                name: "pshufb-memory",
                bytes: &[0x66, 0x0f, 0x38, 0x00, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::ShuffleBytes),
            },
            Self {
                name: "phaddsw-memory",
                bytes: &[0x66, 0x0f, 0x38, 0x03, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Horizontal {
                    bits: 16,
                    subtract: false,
                    saturating: true,
                }),
            },
            Self {
                name: "psignb-memory",
                bytes: &[0x66, 0x0f, 0x38, 0x08, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Sign(8)),
            },
            Self {
                name: "pabsb-memory",
                bytes: &[0x66, 0x0f, 0x38, 0x1c, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Abs(8)),
            },
            Self {
                name: "pblendw-memory",
                bytes: &[0x66, 0x0f, 0x3a, 0x0e, 0x13, 0xaa],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::BlendImmediate(0xaa)),
            },
            Self {
                name: "palignr-memory",
                bytes: &[0x66, 0x0f, 0x3a, 0x0f, 0x13, 0x07],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Align(7)),
            },
            Self {
                name: "pminsd-memory",
                bytes: &[0x66, 0x0f, 0x38, 0x39, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::LaneMinMax {
                    bits: 32,
                    signed: true,
                    maximum: false,
                }),
            },
            Self {
                name: "packuswb-memory",
                bytes: &[0x66, 0x0f, 0x67, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Pack {
                    bits: 8,
                    unsigned: true,
                }),
            },
            Self {
                name: "rcpps-memory",
                bytes: &[0x0f, 0x53, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Reciprocal,
            },
            Self {
                name: "pinsrb-memory",
                bytes: &[0x66, 0x0f, 0x3a, 0x20, 0x13, 0x03],
                width: 1,
                aligned: false,
                effect: Effect::InsertGeneral {
                    width: Width::Byte,
                    lane: 3,
                },
            },
            Self {
                name: "pinsrw-memory",
                bytes: &[0x66, 0x0f, 0xc4, 0x13, 0x07],
                width: 2,
                aligned: false,
                effect: Effect::InsertGeneral {
                    width: Width::Half,
                    lane: 7,
                },
            },
            Self {
                name: "pinsrd-memory",
                bytes: &[0x66, 0x0f, 0x3a, 0x22, 0x13, 0x03],
                width: 4,
                aligned: false,
                effect: Effect::InsertGeneral {
                    width: Width::Word,
                    lane: 3,
                },
            },
            Self {
                name: "pinsrq-memory",
                bytes: &[0x66, 0x48, 0x0f, 0x3a, 0x22, 0x13, 0x01],
                width: 8,
                aligned: false,
                effect: Effect::InsertGeneral {
                    width: Width::Double,
                    lane: 1,
                },
            },
            Self {
                name: "paddusb-memory",
                bytes: &[0x66, 0x0f, 0xdc, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Saturating {
                    bits: 8,
                    signed: false,
                    subtract: false,
                }),
            },
            Self {
                name: "psadbw-memory",
                bytes: &[0x66, 0x0f, 0xf6, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::SumAbsoluteDifference),
            },
            Self {
                name: "punpcklbw-memory",
                bytes: &[0x66, 0x0f, 0x60, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Interleave {
                    bits: 8,
                    high: false,
                }),
            },
            Self {
                name: "punpckhqdq-memory",
                bytes: &[0x66, 0x0f, 0x6d, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Interleave {
                    bits: 64,
                    high: true,
                }),
            },
            Self {
                name: "movdqa-load",
                bytes: &[0x66, 0x0f, 0x6f, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Load,
            },
            Self {
                name: "movdqu-load",
                bytes: &[0xf3, 0x0f, 0x6f, 0x13],
                width: 16,
                aligned: false,
                effect: Effect::Load,
            },
            Self {
                name: "movdqa-store",
                bytes: &[0x66, 0x0f, 0x7f, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Store,
            },
            Self {
                name: "movdqu-store",
                bytes: &[0xf3, 0x0f, 0x7f, 0x13],
                width: 16,
                aligned: false,
                effect: Effect::Store,
            },
            Self {
                name: "movd-load",
                bytes: &[0x66, 0x0f, 0x6e, 0x13],
                width: 4,
                aligned: false,
                effect: Effect::Load,
            },
            Self {
                name: "movd-store",
                bytes: &[0x66, 0x0f, 0x7e, 0x13],
                width: 4,
                aligned: false,
                effect: Effect::Store,
            },
            Self {
                name: "movq-load",
                bytes: &[0xf3, 0x0f, 0x7e, 0x13],
                width: 8,
                aligned: false,
                effect: Effect::Load,
            },
            Self {
                name: "movq-store",
                bytes: &[0x66, 0x0f, 0xd6, 0x13],
                width: 8,
                aligned: false,
                effect: Effect::Store,
            },
            Self {
                name: "paddq-memory",
                bytes: &[0x66, 0x0f, 0xd4, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::Add(64)),
            },
            Self {
                name: "pandn-memory",
                bytes: &[0x66, 0x0f, 0xdf, 0x13],
                width: 16,
                aligned: true,
                effect: Effect::Binary(Kind::AndNot),
            },
        ]
        .into_iter()
        .chain(Self::products())
    }

    pub fn slot(self) -> u64 {
        if self.aligned {
            SLOT
        } else {
            0x6000 - self.width as u64 + 1
        }
    }

    pub fn program(self, prefix: bool) -> Vec<u8> {
        let mut bytes = if prefix {
            vec![0x66, 0x0f, 0x6f, 0xd5, 0x83, 0xc0, 1]
        } else {
            vec![]
        };
        bytes.extend(self.bytes);
        bytes
    }

    pub fn apply(self, ready: &Frame, input: [u8; 16]) -> Frame {
        let mut after = finish(ready, self.bytes.len());
        match self.effect {
            Effect::Load => {
                after.q[2] = [0; 16];
                after.q[2][..self.width].copy_from_slice(&input[..self.width]);
            }
            Effect::Store => {}
            Effect::Binary(kind) => after.q[2] = kind.apply(ready.q[2], input),
            Effect::Reciprocal => after.q[2] = super::reciprocal::evaluate(input),
            Effect::InsertGeneral { width, lane } => {
                let bytes = usize::from(width.bits() / 8);
                let start = usize::from(lane) * bytes;
                after.q[2][start..start + bytes].copy_from_slice(&input[..bytes]);
            }
        }
        after
    }

    pub fn memory_after(self, ready: &Frame, slot: u64, memory: &[u8]) -> Vec<u8> {
        let mut result = memory.to_vec();
        if matches!(self.effect, Effect::Store) {
            result[slot as usize..slot as usize + self.width]
                .copy_from_slice(&ready.q[2][..self.width]);
        }
        result
    }

    pub fn snapshot(self, fixture: &mut Fixture, prefix: bool, slot: u64) -> Snapshot {
        let mut ready = state(fixture);
        ready.gpr[0] = 3;
        ready.gpr[3] = slot;
        let mut trace = vec![ready.clone()];
        if prefix {
            ready.q[2] = ready.q[5];
            ready.pc += 4;
            trace.push(ready.clone());
            ready.gpr[0] = 4;
            ready.flags &= !0x8d5;
            ready.pc += 3;
            trace.push(ready.clone());
        }
        let input = match self.effect {
            Effect::Binary(Kind::Equal(_)) => {
                let mut input = ready.q[2];
                input[0] ^= 1;
                input
            }
            Effect::Binary(Kind::Greater(bits)) => {
                let mut input = ready.q[2];
                for lane in input.chunks_exact_mut(usize::from(bits / 8)) {
                    *lane.last_mut().unwrap() ^= 128;
                }
                input
            }
            _ => vector(8, 0x37),
        };
        fixture.write_bytes(slot as usize, &input);
        let memory = fixture.bytes();
        Snapshot {
            after: self.apply(&ready, input),
            after_memory: self.memory_after(&ready, slot, &memory),
            trace,
            memory,
        }
    }

    pub fn reachable(self, artifact: &Artifact, prefix: bool) -> Vec<usize> {
        let mut fixture = Fixture::new(CAPACITY);
        let mut reached = Vec::new();
        let commit = self.commit_offset(artifact);
        for offset in (0..artifact.code().len()).step_by(4) {
            if fixture.arena.remaining() < artifact.code().len().next_multiple_of(16) {
                fixture.arena = Arena::new(4 << 20).unwrap();
            }
            let snapshot = self.snapshot(&mut fixture, prefix, self.slot());
            let trapped = artifact.with_trap(offset);
            capture(&trapped);
            let code = fixture.publish(trapped);
            let mut state = snapshot.trace[0].clone();
            match fixture.execute(&code, &mut state) {
                Stop::Fault(fault) => {
                    assert_eq!(
                        fault.signal(),
                        libc::SIGTRAP,
                        "{} prefix={prefix} offset={offset}",
                        self.name
                    );
                    let committed = snapshot.check(&fixture, &state, self.name);
                    assert_eq!(
                        committed,
                        offset >= commit,
                        "{} offset={offset} commit={commit}",
                        self.name
                    );
                    reached.push(offset);
                }
                Stop::Boundary(ExitKind::Fallthrough) => {
                    assert_eq!(state, snapshot.after);
                    assert_eq!(fixture.bytes(), snapshot.after_memory);
                }
                other => panic!("{} prefix={prefix} offset={offset}: {other:?}", self.name),
            }
        }
        assert!(!reached.is_empty());
        reached
    }

    pub fn commit_offset(self, artifact: &Artifact) -> usize {
        let store = matches!(self.effect, Effect::Store);
        let insert = matches!(self.effect, Effect::InsertGeneral { .. });
        let word = if insert {
            (match self.width {
                1 => 0x3940_0000,
                2 => 0x7940_0000,
                4 => 0xb940_0000,
                8 => 0xf940_0000,
                _ => unreachable!("PINSR transfer width"),
            }) | (16 << 5)
                | 23
        } else {
            // size 与 opc；寻址可以是无符号立即数、寄存器偏移或非缩放立即数。
            (match self.width {
                4 => 0x8000_0000,
                8 => 0xc000_0000,
                16 => 0x0080_0000,
                _ => unreachable!("SSE transfer width"),
            }) | if store { 0 } else { 1 << 22 }
        };
        let simd_access = |actual: u32| {
            actual & 0x3f00_0000 == 0x3d00_0000
                || actual & 0x3f20_0c00 == 0x3c20_0800
                || actual & 0x3f20_0c00 == 0x3c00_0000
        };
        let offsets: Vec<_> = artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, bytes)| {
                let actual = u32::from_le_bytes(*bytes);
                (if insert {
                    actual == word
                } else {
                    simd_access(actual) && actual & 0xc0c0_0000 == word
                })
                .then_some(i * 4 + 4)
            })
            .collect();
        assert_eq!(
            offsets.len(),
            1,
            "{}: one architectural memory access",
            self.name
        );
        offsets[0]
    }
}

impl Snapshot {
    pub fn check(&self, fixture: &Fixture, state: &Frame, name: &str) -> bool {
        let committed = state.pc == self.after.pc;
        assert!(
            self.trace
                .iter()
                .chain([&self.after])
                .any(|expected| expected == state),
            "{name}: {state:#x?}"
        );
        assert_eq!(
            fixture.bytes(),
            if committed {
                &self.after_memory
            } else {
                &self.memory
            }
            .as_slice(),
            "{name}"
        );
        committed
    }
}

#[test]
fn every_reachable_word_preserves_xmm_flags_and_one_memory_commit_with_a_changed_prefix() {
    let mut reached = 0;
    for probe in Probe::all() {
        for prefix in [false, true] {
            let code = Fixture::artifact(PC, &probe.program(prefix), target());
            reached += probe.reachable(&code, prefix).len();
        }
    }
    eprintln!("SSE2 reachable BRK points={reached}");
}
