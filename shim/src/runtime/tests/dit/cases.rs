//! 少量共享程序及独立的架构结果模型，不借用恢复器生成预期答案。

use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) enum Effect {
    None,
    ReadDit(usize),
    Add { register: usize, flags: bool },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub name: &'static str,
    pub word: u32,
    pub effect: Effect,
    pub kind: ExitKind,
}

impl Case {
    pub(super) fn all() -> [Self; 8] {
        [
            Self {
                name: "nop",
                word: 0xd503_201f,
                effect: Effect::None,
                kind: ExitKind::Fallthrough,
            },
            Self {
                name: "mrs-protected",
                word: 0xd53b_42bc, // MRS X28,DIT。
                effect: Effect::ReadDit(28),
                kind: ExitKind::Fallthrough,
            },
            Self {
                name: "native-adds",
                word: 0xab01_0000, // ADDS X0,X0,X1。
                effect: Effect::Add {
                    register: 0,
                    flags: true,
                },
                kind: ExitKind::Fallthrough,
            },
            Self {
                name: "binary-preserve",
                word: 0x9100_0410, // ADD X16,X0,#1，保护寄存器走软件完成模型。
                effect: Effect::Add {
                    register: 16,
                    flags: false,
                },
                kind: ExitKind::Fallthrough,
            },
            Self {
                name: "binary-a64",
                word: 0xb100_0410, // ADDS X16,X0,#1。
                effect: Effect::Add {
                    register: 16,
                    flags: true,
                },
                kind: ExitKind::Fallthrough,
            },
            Self {
                name: "svc",
                word: 0xd400_0001,
                effect: Effect::None,
                kind: ExitKind::Syscall,
            },
            Self {
                name: "isb",
                word: 0xd503_3fdf,
                effect: Effect::None,
                kind: ExitKind::InstructionSync,
            },
            Self {
                name: "external-branch",
                word: 0x1400_0010,
                effect: Effect::None,
                kind: ExitKind::Jump,
            },
        ]
    }

    pub(super) fn words(self, before: &Frame) -> [u32; 2] {
        [msr_immediate(u32::from(before.flags & DIT == 0)), self.word]
    }

    pub(super) fn after(self, before: &Frame) -> Frame {
        let mut expected = before.clone();
        expected.flags ^= DIT;
        expected.pc = if self.kind == ExitKind::Jump {
            PC + 4 + 64
        } else {
            PC + 8
        };
        match self.effect {
            Effect::None => {}
            Effect::ReadDit(register) => expected.gpr[register] = expected.flags & DIT,
            Effect::Add { register, flags } => {
                // 独立输入是 u64::MAX+1，不使用 IR 或 emitted code 计算结果。
                expected.gpr[register] = 0;
                if flags {
                    expected.flags = (expected.flags & !NZCV) | ADDED_NZCV;
                }
            }
        }
        expected
    }
}
