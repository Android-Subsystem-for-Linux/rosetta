//! 实际共享源码、独立 guest 效果及可选真实晚发布输入。
use super::*;
use crate::frontend::{Block, Scan};

const TARGET: [u32; 9] = [
    0x1400_0002, // B payload; this real data gap is not a code dependency.
    0xffff_ffff,
    0x9100_2400, // ADD x0,#9.
    0x9100_1c21, // ADD x1,#7.
    0xd503_201f,
    0xd503_201f,
    0xd503_201f,
    0xd503_201f,
    SVC,
];
const FLAGS: u64 = 0x1e000;

pub(super) struct Program {
    pub caller: Arc<Executable>,
    pub target: Arc<Executable>,
    pub probe: Arc<Executable>,
    pub input: Frame,
    pub late: Option<Artifact>,
}

impl Program {
    pub fn target() -> Artifact {
        let bytes: Vec<_> = TARGET.iter().flat_map(|word| word.to_le_bytes()).collect();
        let source = Source::new(Isa::A64, CALLEE, bytes).unwrap();
        let Scan::Complete(block) = Block::scan(CALLEE, source, target().guest_a64()).unwrap()
        else {
            panic!("ordinary test target must be complete")
        };
        assert_eq!(block.source().segments().len(), 2);
        assert_eq!(block.source().segments()[0].bytes().len(), 4);
        assert_eq!(block.source().segments()[1].bytes().len(), 28); // 16 + 8 + 4.
        Compiler::compile_block(block, target()).unwrap()
    }

    pub fn new(fixture: &mut Fixture, mode: Mode) -> Self {
        let mut input = fixture.input(CALLER);
        let (words, late) = if mode == Mode::Epoch {
            unsafe {
                fixture.space.map([
                    FLAGS,
                    PAGE,
                    (libc::PROT_READ | libc::PROT_WRITE) as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    7,
                    FLAGS,
                ])
            }
            .unwrap();
            input.gpr[9] = 1;
            input.gpr[16] = FLAGS;
            input.gpr[17] = FLAGS + 4;
            (
                vec![
                    0x9100_1400,
                    0x889f_fe09,
                    0x88df_fe2a,
                    0x34ff_ffea,
                    Fixture::branch(CALLER + 16, CALLEE, true),
                ],
                Some(fixture.artifact(LAST, &[0xd503_201f, SVC])),
            )
        } else {
            let edge = if mode == Mode::ReturnGuardMiss {
                input.gpr[30] = CALLEE;
                RET
            } else {
                Fixture::branch(CALLER + 4, CALLEE, true)
            };
            (vec![0x9100_1400, edge], None)
        };
        let caller = fixture.publish(CALLER, &words);
        fixture.words(CALLEE, &TARGET);
        let target = fixture.install(Self::target());
        let probe = fixture.publish(REMOTE, &[0x9100_1c84, SVC]); // ADD x4,#7.
        if mode == Mode::TagMiss {
            fixture.publish(CALLEE + PAGE, &[SVC]);
        } else if matches!(mode, Mode::GuardMiss | Mode::ReturnGuardMiss) {
            fixture.words(CALLEE + 8, &[0x9100_3400]);
        }
        Self {
            caller,
            target,
            probe,
            input,
            late,
        }
    }

    pub fn flags(space: &AddressSpace) -> (&AtomicU32, &AtomicU32) {
        let started = unsafe { &*(space.host_address(FLAGS, 4).unwrap() as *const AtomicU32) };
        let ready = unsafe { &*(space.host_address(FLAGS + 4, 4).unwrap() as *const AtomicU32) };
        (started, ready)
    }

    pub fn at_target(&self, base: u64, mode: Mode) -> Frame {
        let mut expected = self.input.clone();
        expected.gpr[0] += 5;
        if mode != Mode::ReturnGuardMiss {
            expected.gpr[30] = CALLER + if mode == Mode::Epoch { 20 } else { 8 };
        }
        if mode == Mode::Epoch {
            expected.gpr[10] = 1;
        }
        expected.pc = CALLEE;
        expected.window_base = base;
        expected.exit = if mode == Mode::ReturnGuardMiss {
            ExitKind::Return
        } else {
            ExitKind::Call
        }
        .encode(4);
        expected
    }

    pub fn exit_store(artifact: &Artifact) -> u64 {
        let prefix = artifact.chain_offset().unwrap() as usize;
        let store = 0xf900_0000 | ((Frame::EXIT / 8) << 10) | (28 << 5) | 17;
        let index = artifact.code()[prefix..]
            .as_chunks::<4>()
            .0
            .iter()
            .position(|bytes| u32::from_le_bytes(*bytes) == store)
            .unwrap();
        index as u64 * 4
    }
}
