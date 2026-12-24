use super::*;

impl Program {
    /// 查表与目标入口的每个 PC 都在某个产物内：通知按该产物恢复点离场。
    pub(super) fn check_first(&self, case: Case, base: u64, stopped: Stop, current: &Frame) {
        let expected = self.at_target(base, case.mode);
        assert_eq!(
            stopped,
            Stop::Interrupted,
            "{} real-notice exit",
            case.key()
        );
        assert_eq!(current, &expected, "{} complete guest state", case.key());
    }
}
