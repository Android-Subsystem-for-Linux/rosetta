//! 停表后检查全部应保留现场及完整数据；不由恢复PC反推期待值。

use super::*;

impl Case {
    pub(super) fn check_frame(&self, actual: &Frame) {
        assert_eq!(actual.pc, self.input.gpr[30] + 4);
        assert_eq!(actual.sp, self.input.sp);
        for (index, (actual, expected)) in actual.gpr.iter().zip(&self.input.gpr).enumerate() {
            if self.kernel.clobbered() & (1 << index) == 0 {
                assert_eq!(actual, expected, "{} x{index}", self.kernel.name());
            }
        }
        assert_eq!(actual.q, self.input.q);
        assert_eq!(actual.tls, self.input.tls);
        assert_eq!(actual.fpcr, self.input.fpcr);
        assert_eq!(actual.fpsr, self.input.fpsr);
        assert_eq!(
            actual.flags,
            if self.kernel == Kernel::Empty {
                self.input.flags
            } else {
                0x6000_0000
            }
        );
    }

    pub(super) fn check_data(&self) {
        let actual =
            unsafe { std::slice::from_raw_parts((self.base + DATA) as *const u8, self.data.len()) };
        assert!(
            actual == self.data.as_slice(),
            "{} changed read-only input data",
            self.kernel.name()
        );
    }
}
