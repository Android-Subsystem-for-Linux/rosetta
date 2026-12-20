use super::*;

impl Case {
    pub fn initial(self) -> Frame {
        let mut value = frame(self.isa);
        value.pc = 0x1000;
        value.flags = if self.isa == Isa::A64 {
            0xb000_1000
        } else {
            0x202
        };
        value.fpcr = 0x0040_0000;
        value.fpsr = 0x0800_0000;
        if let Mode::Dit { guest: true, .. } = self.mode {
            value.flags |= DIT;
        }
        if self.isa == Isa::X64 {
            value.gpr[0] = u64::MAX;
        }
        value
    }

    pub fn completed(self, input: &Frame) -> Frame {
        let mut expected = input.clone();
        if self.isa == Isa::A64 {
            expected.gpr[0] = expected.gpr[0].wrapping_add(7);
            expected.gpr[2] = expected.tls[0];
            expected.pc = 0x100c;
            if matches!(self.mode, Mode::Dit { .. }) {
                expected.flags ^= DIT;
                expected.pc += 4;
            }
        } else {
            expected.pc = 0x1003;
            expected.gpr[1] = expected.pc;
            expected.gpr[11] = expected.flags;
        }
        expected
    }

    pub fn check(self, actual: &Frame, expected: &Frame, label: &str) {
        let count = if self.isa == Isa::A64 { 31 } else { 16 };
        assert_eq!(
            &actual.gpr[..count],
            &expected.gpr[..count],
            "{} {label} GPR",
            self.key()
        );
        assert_eq!(
            (actual.sp, actual.pc, actual.flags),
            (expected.sp, expected.pc, expected.flags),
            "{} {label} SP/PC/flags",
            self.key()
        );
        assert_eq!(
            actual.tls,
            expected.tls,
            "{} {label} TLS/FS/GS shadow",
            self.key()
        );
        assert_eq!(
            actual.q,
            expected.q,
            "{} {label} shared FP shadow",
            self.key()
        );
        assert_eq!(
            (actual.fpcr, actual.fpsr),
            (expected.fpcr, expected.fpsr),
            "{} {label} FP control",
            self.key()
        );
        assert_eq!((actual.host_sp, actual.entry), (0, 0));
        assert_eq!(actual.isa(), expected.isa());
    }
}
