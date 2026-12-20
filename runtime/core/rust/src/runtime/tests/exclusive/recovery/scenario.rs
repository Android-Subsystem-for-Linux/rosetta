use super::*;
use crate::frontend::{Block, Scan};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scenario {
    Gpr,
    Stack,
    Vectors,
    Middle,
}

impl Scenario {
    pub fn case(self) -> Case {
        Case {
            size: 3,
            acquire: true,
            release: true,
            base: if self == Self::Stack { 31 } else { 27 },
            data: 16,
            status: 17,
            mask: 28,
        }
    }

    pub fn words(self) -> Vec<u32> {
        let case = self.case();
        if self == Self::Middle {
            let ordinary = case.words();
            return vec![
                ordinary[1],
                case.store(),
                0x3500_0051, // CBNZ w17, entry @ +16.
                0x1400_0003, // Successful path exits to +24.
                case.load(), // Actual entry in the middle of the Source.
                0x17ff_fffb, // Active-monitor B back to ORR @ +0.
            ];
        }
        let mut words = Vec::new();
        if self == Self::Vectors {
            words.extend([0xd53b_d052, 0xd51b_d05c]);
        }
        words.extend(case.words());
        if self == Self::Vectors {
            words.extend((0..31).map(|register| 0xaa1f_001f | (register << 5)));
        }
        words
    }

    pub fn entry(self) -> u64 {
        PC + if self == Self::Middle { 16 } else { 0 }
    }

    pub fn end(self) -> u64 {
        PC + self.words().len() as u64 * 4
    }

    pub fn load_pc(self) -> u64 {
        match self {
            Self::Middle => PC + 16,
            Self::Vectors => PC + 8,
            _ => PC,
        }
    }

    pub fn orr_pc(self) -> u64 {
        if self == Self::Middle {
            PC
        } else {
            self.load_pc() + 4
        }
    }

    pub fn store_pc(self) -> u64 {
        self.orr_pc() + 4
    }

    pub fn exit(self) -> ExitKind {
        if self == Self::Middle {
            ExitKind::Jump
        } else {
            ExitKind::Fallthrough
        }
    }

    pub fn input(self) -> Frame {
        let mut state = frame(Isa::A64);
        state.pc = self.entry();
        state.gpr[28] = MASK;
        if self == Self::Stack {
            state.sp = OFFSET;
        } else {
            state.gpr[27] = OFFSET;
        }
        state.flags = 0xb000_0000;
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0000;
        state
    }

    pub fn artifact(self) -> Artifact {
        let bytes: Vec<_> = self
            .words()
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        let source = Source::new(Isa::A64, PC, bytes).unwrap();
        let artifact = if self == Self::Middle {
            let Scan::Complete(block) =
                Block::scan(self.entry(), source, target().guest_a64()).unwrap()
            else {
                panic!("complete middle-entry source requested more bytes");
            };
            assert_eq!(block.source().start(), PC);
            assert_eq!(block.entry(), PC + 16);
            assert!(block.deferred().is_empty());
            Compiler::compile_block(block, target()).unwrap()
        } else {
            Compiler::compile(source, target()).unwrap()
        };
        assert_eq!(
            (artifact.entry(), artifact.source().end()),
            (self.entry(), self.end())
        );
        if self == Self::Vectors {
            assert!(artifact.layouts().iter().any(|layout| {
                layout.saved_vectors != 0
                    && !layout.tls.is_empty()
                    && layout
                        .bindings
                        .iter()
                        .any(|binding| matches!(binding.location, Location::VectorLane { .. }))
            }));
        } else {
            assert!(
                artifact
                    .layouts()
                    .iter()
                    .all(|layout| layout.saved_vectors == 0)
            );
        }
        capture(&artifact);
        artifact
    }
}
