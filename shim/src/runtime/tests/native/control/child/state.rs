use super::*;

impl Program {
    pub(super) fn check_first(&self, case: Case, base: u64, stopped: Stop, current: &Frame) {
        let mut expected = self.at_target(base, case.mode);
        let stop = match case.segment {
            Segment::Prefix | Segment::PendingPrefix => {
                if case.segment == Segment::PendingPrefix
                    && case.offset > Self::exit_store(self.target.artifact())
                {
                    expected.exit = ExitKind::Jump.encode(0);
                }
                Stop::Interrupted
            }
            Segment::Helper | Segment::Compare => match case.mode {
                Mode::Hit | Mode::Epoch => {
                    expected.exit = ExitKind::Jump.encode(0);
                    Stop::Boundary(ExitKind::Jump)
                }
                Mode::TagMiss | Mode::GuardMiss => Stop::Boundary(ExitKind::Call),
                Mode::ReturnGuardMiss => Stop::Boundary(ExitKind::Return),
            },
        };
        assert_eq!(stopped, stop, "{} real-notice exit", case.key());
        assert_eq!(current, &expected, "{} complete guest state", case.key());
    }
}
