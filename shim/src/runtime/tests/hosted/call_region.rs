//! 同一真实 TC 完成后再次激活；同页递归闭包不缓存 Context 的旧观察。
mod ic;
mod source;
use super::*;

impl Fixture {
    fn call_region_program(&self, step: u32) {
        self.extra.words(
            0,
            &[
                0x3400_00a0,                // CBZ W0,RET at +20.
                0x5100_0400,                // SUB W0,W0,#1.
                0x97ff_fffe,                // BL entry.
                0x9100_0021 | (step << 10), // ADD X1,X1,#step.
                0xd400_0001,
                0xd65f_03c0,
            ],
        );
    }

    fn call_region_run(&self, input: &Frame, step: u64) {
        self.enqueue(input, false);
        assert_eq!(
            self.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_SYSCALL_TRAP
        );
        let mut expected = input.clone();
        expected.gpr[0] = 0;
        expected.gpr[1] += step;
        expected.gpr[30] = SECOND + 12;
        expected.pc = SECOND + 20;
        assert_eq!(self.read_frame(), expected);
        let observed = self.executor.observed_code();
        let owner = observed
            .entries
            .iter()
            .find(|entry| entry.0 == SECOND)
            .unwrap();
        assert_eq!(owner.4, 24, "one real Source includes the continuation");
        assert!(
            !observed.entries.iter().any(|entry| entry.0 == SECOND + 12),
            "RET must stay in its Artifact"
        );
    }

    fn call_region_capture(&self, label: &str) {
        let observed = self.executor.observed_code();
        eprintln!("call-region {label}: {observed:#?}");
        if let Ok(path) = std::env::var("SHIM_EMIT_DIR") {
            self.executor
                .export_observed_code(
                    &std::path::Path::new(&path).join(format!("call-region-{label}")),
                )
                .unwrap();
        }
    }
}
