use super::*;

#[derive(Debug)]
pub(super) struct CallCase {
    pub name: &'static str,
    pub pc: u64,
    pub bytes: Vec<u8>,
    pub target: u64,
    pub registers: Vec<(usize, u64)>,
    pub tls: Vec<(usize, u64)>,
    pub memory: Option<(u64, u64)>,
}

impl CallCase {
    fn new(name: &'static str, bytes: &[u8], target: u64) -> Self {
        Self {
            name,
            pc: PC,
            bytes: bytes.to_vec(),
            target,
            registers: Vec::new(),
            tls: Vec::new(),
            memory: None,
        }
    }

    pub fn direct() -> Self {
        Self::new("relative-positive", &[0xe8, 0x10, 0, 0, 0], PC + 21)
    }

    pub fn overlap() -> Self {
        let mut case = Self::new(
            "memory-overwrites-target",
            &[0xff, 0x54, 0x24, 0xf8],
            0x4321,
        );
        case.memory = Some((STACK - 8, case.target));
        case
    }

    pub fn registers() -> Vec<Self> {
        let mut cases = vec![
            Self::direct(),
            Self::new("relative-negative", &[0xe8, 0xfb, 0xff, 0xff, 0xff], PC),
        ];
        for (register, name) in [
            "rax",
            "rcx",
            "rdx",
            "rbx",
            "rsp-before-push",
            "rbp",
            "rsi",
            "rdi",
            "r8",
            "r9",
            "r10",
            "r11",
            "r12",
            "r13",
            "r14",
            "r15",
        ]
        .into_iter()
        .enumerate()
        {
            let mut bytes = Vec::new();
            if register >= 8 {
                bytes.push(0x41);
            }
            bytes.extend([0xff, 0xd0 | (register as u8 & 7)]);
            let target = if register == 4 {
                STACK
            } else {
                0x7fff_2345_6789
            };
            let mut case = Self::new(name, &bytes, target);
            case.registers.push((register, target));
            cases.push(case);
        }
        let mut high = Self::new(
            "high-rip-negative",
            &[0xe8, 0xfb, 0xff, 0xff, 0xff],
            0x7fff_1234_1003,
        );
        high.pc = high.target;
        cases.push(high);
        cases
    }

    pub fn memory() -> Vec<Self> {
        let mut cases = vec![Self::overlap()];
        for (name, bytes, slot, registers, tls) in [
            ("rsp", vec![0xff, 0x14, 0x24], STACK, vec![], vec![]),
            (
                "rsp-index",
                vec![0xff, 0x54, 0x4c, 0x08],
                STACK + 14,
                vec![(1, 3)],
                vec![],
            ),
            ("rax", vec![0xff, 0x10], 0x400, vec![(0, 0x400)], vec![]),
            (
                "fs",
                vec![0x64, 0xff, 0x10],
                0x409,
                vec![(0, 9)],
                vec![(2, 0x400)],
            ),
            (
                "gs",
                vec![0x65, 0xff, 0x10],
                0x609,
                vec![(0, 9)],
                vec![(3, 0x600)],
            ),
            (
                "address32",
                vec![0x67, 0xff, 0x10],
                0x400,
                vec![(0, 0xdead_beef_0000_0400)],
                vec![],
            ),
            (
                "fs-sib",
                vec![0x64, 0xff, 0x54, 0x88, 5],
                0x41a,
                vec![(0, 9), (1, 3)],
                vec![(2, 0x400)],
            ),
            (
                "gs-sib",
                vec![0x65, 0xff, 0x54, 0x88, 5],
                0x61a,
                vec![(0, 9), (1, 3)],
                vec![(3, 0x600)],
            ),
            (
                "address32-sib-noise",
                vec![0x67, 0xff, 0x54, 0x88, 5],
                0x411,
                vec![(0, 0xdead_beef_0000_0400), (1, 0xface_cafe_0000_0003)],
                vec![],
            ),
            (
                "address32-fs-wrap",
                vec![0x64, 0x67, 0xff, 0x50, 0x10],
                0x508,
                vec![(0, 0xffff_fff8)],
                vec![(2, 0x500)],
            ),
        ] {
            let mut case = Self::new(name, &bytes, 0x7fff_abcd_1234);
            case.memory = Some((slot, case.target));
            case.registers = registers;
            case.tls = tls;
            cases.push(case);
        }
        cases.extend(Self::constant_memory());
        cases
    }

    pub fn rip_relative() -> Self {
        let mut bytes = vec![0xff, 0x15];
        bytes.extend_from_slice(&(0x400i32 - (PC as i32 + 6)).to_le_bytes());
        let mut case = Self::new("rip-relative", &bytes, 0x1234_5678_9876);
        case.memory = Some((0x400, case.target));
        case
    }

    fn constant_memory() -> Vec<Self> {
        let mut absolute = Self::new("absolute", &[0xff, 0x14, 0x25, 0, 4, 0, 0], 0x1234);
        absolute.memory = Some((0x400, absolute.target));
        let mut eip = Self::new(
            "eip-wrap",
            &[0x67, 0xff, 0x15, 0xf6, 0xf3, 0xff, 0xff],
            0x5678,
        );
        eip.pc = 0x1_0000_1003;
        eip.memory = Some((0x400, eip.target));
        vec![Self::rip_relative(), absolute, eip]
    }
}
