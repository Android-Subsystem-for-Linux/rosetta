use super::*;
use crate::ir::Tls;

pub(super) struct Case {
    pub name: &'static str,
    pub jump: &'static [u8],
    pub registers: &'static [(usize, u64)],
    pub tls: &'static [(Tls, u64)],
    pub slot: Option<u64>,
    pub target: u64,
    pub after_add: bool,
}

impl Case {
    // 独立编码与手算地址表；目标槽不从被测译码结果反推。
    pub fn all() -> Vec<Self> {
        let mut cases = vec![
            Self {
                name: "rax",
                jump: &[0xff, 0xe0],
                registers: &[(0, DESTINATION)],
                tls: &[],
                slot: None,
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "rsp",
                jump: &[0xff, 0xe4],
                registers: &[(4, DESTINATION)],
                tls: &[],
                slot: None,
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "r15",
                jump: &[0x41, 0xff, 0xe7],
                registers: &[(15, DESTINATION)],
                tls: &[],
                slot: None,
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "unaligned-slot",
                jump: &[0xff, 0x20],
                registers: &[(0, 0x4003)],
                tls: &[],
                slot: Some(0x4003),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "cross-page-slot",
                jump: &[0xff, 0x20],
                registers: &[(0, 0x3ffc)],
                tls: &[],
                slot: Some(0x3ffc),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "stack-slot",
                jump: &[0xff, 0x64, 0x24, 0xf8],
                registers: &[],
                tls: &[],
                slot: Some(STACK - 8),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "indexed-slot",
                jump: &[0xff, 0x64, 0x4c, 8],
                registers: &[(1, 0x20)],
                tls: &[],
                slot: Some(STACK + 0x48),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "rip-slot",
                jump: &[0xff, 0x25, 0xf7, 0x1f, 0, 0],
                registers: &[],
                tls: &[],
                slot: Some(0x4000),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "bnd-rip-slot",
                jump: &[0xf2, 0xff, 0x25, 0xf6, 0x1f, 0, 0],
                registers: &[],
                tls: &[],
                slot: Some(0x4000),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "fs32-slot",
                jump: &[0x64, 0x67, 0xff, 0x60, 0x10],
                registers: &[(0, 0x1234_5678_0000_1000)],
                tls: &[(Tls::Fs, 0x3000)],
                slot: Some(0x4010),
                target: DESTINATION,
                after_add: false,
            },
            Self {
                name: "gs-slot",
                jump: &[0x65, 0xff, 0x20],
                registers: &[(0, 0x1000)],
                tls: &[(Tls::Gs, 0x5000)],
                slot: Some(0x6000),
                target: DESTINATION,
                after_add: false,
            },
        ];
        for (name, jump, slot, target) in [
            ("add-register", &[0xff, 0xe0][..], None, 0x4000),
            ("add-memory", &[0xff, 0x20][..], Some(0x4000), DESTINATION),
        ] {
            cases.push(Self {
                name,
                jump,
                slot,
                target,
                after_add: true,
                registers: &[(0, 0x3000), (3, 0x1000)],
                tls: &[],
            });
        }
        cases
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = if self.after_add {
            vec![0x48, 0x01, 0xd8]
        } else {
            Vec::new()
        };
        bytes.extend_from_slice(self.jump);
        bytes
    }

    pub fn jump_pc(&self) -> u64 {
        PC + if self.after_add { 3 } else { 0 }
    }

    pub fn prepare(&self, fixture: &mut Fixture) -> Frame {
        fixture.write_bytes(0, &vec![0xa5; 128 * 1024]);
        let mut before = fixture.state(PC, STACK);
        before.flags = 0x202;
        for &(register, value) in self.registers {
            before.gpr[register] = value;
        }
        for &(slot, value) in self.tls {
            before.tls[slot as usize] = value;
        }
        if let Some(slot) = self.slot {
            fixture.write(slot, self.target);
        }
        before
    }

    pub fn before_jump(&self, before: &Frame) -> Frame {
        let mut expected = before.clone();
        if self.after_add {
            expected.gpr[0] = 0x4000;
            // 0x3000 + 0x1000：只有低字节偶校验 PF 置位，其余算术位清零。
            expected.flags = 0x206;
        }
        expected.pc = self.jump_pc();
        expected
    }

    pub fn jumped(&self, before: &Frame) -> Frame {
        let mut expected = self.before_jump(before);
        expected.pc = self.target;
        expected.exit = ExitKind::Jump.encode(self.jump.len() as u8);
        expected
    }
}
