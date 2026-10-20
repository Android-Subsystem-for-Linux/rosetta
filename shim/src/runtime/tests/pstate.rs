//! 仅验证 PSTATE carrier：NZCV 由实际 A64 执行，其余位只作不透明保存。
//! 本测试不宣称 DIT、SS、TCO 等非 NZCV 状态已具有执行语义。

use super::*;

mod faults;
mod host;
mod normal;
mod recovery;

const PC: u64 = 0x1000;
const NZCV: u64 = 0xf000_0000;
const INITIAL_NZCV: u64 = 0x9000_0000;
const ADDED_NZCV: u64 = 0x6000_0000; // u64::MAX + 1：Z=1、C=1。
const OPAQUE: [u64; 2] = [0x9d63_b58a_05c3_6a91, 0x42e7_c19b_0a95_d26e];

#[derive(Clone, Copy, Debug)]
struct Case {
    name: &'static str,
    word: u32,
    kind: ExitKind,
    next_pc: u64,
    adds: bool,
    writes_zero: bool,
}

impl Case {
    fn all() -> [Self; 8] {
        [
            Self {
                name: "nop",
                word: 0xd503_201f,
                kind: ExitKind::Fallthrough,
                next_pc: PC + 4,
                adds: false,
                writes_zero: false,
            },
            Self {
                name: "native-add",
                word: 0x8b01_0000,
                kind: ExitKind::Fallthrough,
                next_pc: PC + 4,
                adds: false,
                writes_zero: true,
            },
            Self {
                name: "binary-adds",
                word: 0xb100_0400,
                kind: ExitKind::Fallthrough,
                next_pc: PC + 4,
                adds: true,
                writes_zero: true,
            },
            Self {
                name: "native-adds",
                word: 0xab01_0000,
                kind: ExitKind::Fallthrough,
                next_pc: PC + 4,
                adds: true,
                writes_zero: true,
            },
            Self {
                name: "binary-add",
                word: 0x9100_0400,
                kind: ExitKind::Fallthrough,
                next_pc: PC + 4,
                adds: false,
                writes_zero: true,
            },
            Self {
                name: "svc",
                word: 0xd400_0001,
                kind: ExitKind::Syscall,
                next_pc: PC + 4,
                adds: false,
                writes_zero: false,
            },
            Self {
                name: "isb",
                word: 0xd503_3fdf,
                kind: ExitKind::InstructionSync,
                next_pc: PC + 4,
                adds: false,
                writes_zero: false,
            },
            Self {
                name: "external-branch",
                word: 0x1400_0010,
                kind: ExitKind::Jump,
                next_pc: PC + 64,
                adds: false,
                writes_zero: false,
            },
        ]
    }

    fn after(self, before: &Frame) -> Frame {
        let mut expected = before.clone();
        expected.pc = self.next_pc;
        if self.writes_zero {
            expected.gpr[0] = 0;
        }
        if self.adds {
            expected.flags = (before.flags & !NZCV) | ADDED_NZCV;
        }
        expected
    }
}

fn input(opaque: u64) -> Frame {
    assert_eq!(opaque & NZCV, 0);
    let mut frame = frame(Isa::A64);
    frame.gpr[0] = u64::MAX;
    frame.gpr[1] = 1;
    frame.flags = opaque | INITIAL_NZCV;
    frame.fpcr = 0x0040_0000;
    frame.fpsr = 0x0800_0000;
    frame.pc = PC;
    frame
}

fn assert_frame(actual: &Frame, expected: &Frame) {
    assert_eq!(actual.gpr, expected.gpr);
    assert_eq!(actual.sp, expected.sp);
    assert_eq!(actual.pc, expected.pc);
    assert_eq!(actual.flags, expected.flags);
    assert_eq!(actual.tls, expected.tls);
    assert_eq!(actual.q, expected.q);
    assert_eq!((actual.fpcr, actual.fpsr), (expected.fpcr, expected.fpsr));
}
