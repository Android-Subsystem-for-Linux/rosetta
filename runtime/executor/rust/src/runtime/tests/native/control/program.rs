//! 实际共享源码、独立 guest 效果及可选的真实晚发布目标。
use super::*;
use crate::frontend::{Block, Scan};
use std::sync::atomic::AtomicU32;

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
const FLAGS: u64 = 0x1_c000;

pub(super) struct Program {
    pub caller: Arc<Executable>,
    pub target: Option<Arc<Executable>>,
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
        Compiler::compile_block(block, target()).unwrap()
    }

    fn caller_words(mode: Mode) -> Vec<u32> {
        if mode == Mode::Late {
            vec![
                0x9100_1400, // ADD x0,#5.
                0x889f_fe09, // STLR w9,[x16]: entered the caller.
                0x88df_fe2a, // LDAR w10,[x17]: target not admitted until ready=1.
                0x34ff_ffea, // CBZ w10, preceding LDAR.
                Fixture::branch(CALLER + 16, CALLEE, true),
            ]
        } else {
            vec![0x9100_1400, Fixture::branch(CALLER + 4, CALLEE, true)]
        }
    }

    /// 父进程与子进程按同一输入编译，得到相同的出口偏移。
    pub fn caller_artifact(mode: Mode) -> Artifact {
        let bytes: Vec<_> = Self::caller_words(mode)
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        Compiler::compile(Source::new(Isa::A64, CALLER, bytes).unwrap(), target()).unwrap()
    }

    pub fn new(fixture: &mut Fixture, mode: Mode) -> Self {
        let mut input = fixture.input(CALLER);
        if mode == Mode::Late {
            let host_page = fixture.space.host_page_size();
            unsafe {
                fixture.space.map([
                    FLAGS,
                    host_page,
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
        }
        let caller = fixture.publish(CALLER, &Self::caller_words(mode));
        fixture.words(CALLEE, &TARGET);
        let (target, late) = match mode {
            Mode::Hit => (Some(fixture.install(Self::target())), None),
            Mode::Late => (None, Some(Self::target())),
            Mode::Miss => (None, None),
        };
        let probe = fixture.publish(REMOTE, &[0x9100_1c84, SVC]); // ADD x4,#7.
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

    /// 调用已提交、尚未执行目标任何指令时的完整现场；出口类型保持输入值。
    pub fn at_target(&self, base: u64, mode: Mode) -> Frame {
        let mut expected = self.input.clone();
        expected.gpr[0] += 5;
        expected.gpr[30] = CALLER + if mode == Mode::Late { 20 } else { 8 };
        if mode == Mode::Late {
            expected.gpr[10] = 1;
        }
        expected.pc = CALLEE;
        expected.window_base = base;
        expected
    }
}
