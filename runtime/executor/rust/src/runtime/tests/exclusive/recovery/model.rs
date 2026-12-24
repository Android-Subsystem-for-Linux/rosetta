//! 独立源码级状态模型；store 成功/失败由实际整页内存判定，不信恢复后的 Ws。
use super::*;

pub(super) struct Model {
    scenario: Scenario,
    before: Frame,
}

impl Model {
    pub fn new(scenario: Scenario) -> Self {
        Self {
            scenario,
            before: scenario.input(),
        }
    }

    fn body(&self, pc: u64, data: Option<u64>, status: Option<u64>) -> Frame {
        let mut expected = self.before.clone();
        expected.pc = pc;
        if self.scenario == Scenario::Vectors {
            expected.gpr[18] = self.before.tls[0];
            expected.tls[0] = MASK;
        }
        if let Some(data) = data {
            expected.gpr[16] = data;
        }
        if let Some(status) = status {
            expected.gpr[17] = status;
        }
        expected
    }

    fn normalize(&self, actual: &Frame, base: u64) -> Frame {
        assert_eq!(actual.window_base, base);
        assert_eq!((actual.host_sp, actual.entry), (0, 0));
        let exit = self
            .scenario
            .exit()
            .encode(if self.scenario == Scenario::Middle {
                4
            } else {
                0
            });
        assert!(actual.exit == 0 || actual.exit == exit);
        let mut logical = actual.clone();
        logical.window_base = 0;
        logical.exit = 0;
        logical
    }

    fn expected(&self, phase: Phase, stored: bool) -> (Frame, bool) {
        let scene = self.scenario;
        match phase {
            Phase::Initial => (self.before.clone(), false),
            Phase::BeforeLoad => (self.body(scene.load_pc(), None, None), false),
            Phase::AfterLoad => (self.body(scene.load_pc() + 4, Some(INITIAL), None), false),
            Phase::BeforeOrr => (self.body(scene.orr_pc(), Some(INITIAL), None), false),
            Phase::AfterOrr | Phase::BeforeStore => (
                self.body(scene.store_pc(), Some(INITIAL | MASK), None),
                false,
            ),
            Phase::AfterStore => (
                self.body(
                    scene.store_pc() + 4,
                    Some(INITIAL | MASK),
                    Some(u64::from(!stored)),
                ),
                stored,
            ),
            Phase::Finished => (self.body(scene.end(), Some(INITIAL | MASK), Some(0)), true),
        }
    }

    pub fn assert_phase(&self, actual: &Frame, stored: bool, phase: Phase, base: u64) {
        let (expected, memory) = self.expected(phase, stored);
        assert_eq!(stored, memory, "{phase:?}");
        assert_eq!(self.normalize(actual, base), expected, "{phase:?}");
    }

    pub fn assert_state(&self, actual: &Frame, stored: bool, base: u64) {
        let actual = self.normalize(actual, base);
        let mut states = vec![(self.before.clone(), false)];
        if self.scenario == Scenario::Vectors {
            let mut read = self.before.clone();
            read.pc = PC + 4;
            read.gpr[18] = self.before.tls[0];
            states.push((read, false));
        }
        for phase in [
            Phase::BeforeLoad,
            Phase::AfterLoad,
            Phase::BeforeOrr,
            Phase::AfterOrr,
            Phase::BeforeStore,
            Phase::Finished,
        ] {
            states.push(self.expected(phase, stored));
        }
        states.push(self.expected(Phase::AfterStore, stored));
        if self.scenario == Scenario::Middle {
            states.push((self.body(PC + 12, Some(INITIAL | MASK), Some(0)), true));
        } else {
            for pc in (self.scenario.store_pc() + 8..=self.scenario.end()).step_by(4) {
                states.push((self.body(pc, Some(INITIAL | MASK), Some(0)), true));
            }
        }
        assert!(
            states
                .iter()
                .any(|(state, memory)| state == &actual && *memory == stored),
            "outside the independent source model: scenario={:?} stored={stored} actual={actual:#?}",
            self.scenario
        );
    }
}
