//! 实际enqueue→State::run→TC完成；队列和固定边界保留，校验在停表后。

use super::*;

impl Case {
    pub(in crate::runtime::tests::hosted::algorithms) fn measure(
        &self,
        engine: bool,
        phase: &'static str,
        pass: usize,
        deadline: Instant,
    ) -> Sample {
        self.file.write_all_at(&[0; 4096], STACK_OFFSET).unwrap();
        let tid = if engine {
            self.tid
        } else {
            unsafe { libc::gettid() }
        };
        scheduling::verify(self.cpu, tid);
        let cpu_before = scheduling::processor(tid);
        assert_eq!(cpu_before, self.cpu as i32);
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "original 1800s suite budget exhausted"
        );
        let cpu_start = scheduling::cpu_ns(tid);
        let started = Instant::now();
        let (native_value, state) = if engine {
            self.fixture.enqueue(&self.input, false);
            (0, self.fixture.completed(remaining))
        } else {
            let value = unsafe {
                self.native.call(
                    self.base + DATA,
                    self.nodes,
                    self.repeats,
                    self.base + self.input.sp,
                )
            };
            (value, SYSMSG__CONTEXT_STATE_SYSCALL_TRAP)
        };
        let ns = started.elapsed().as_nanos() as u64;
        let cpu_ns = scheduling::cpu_ns(tid) - cpu_start;
        let cpu_after = scheduling::processor(tid);
        assert_eq!(cpu_after, self.cpu as i32);
        assert_eq!(state, SYSMSG__CONTEXT_STATE_SYSCALL_TRAP);
        let checksum = if engine {
            let actual = self.fixture.read_frame();
            self.check_frame(&actual);
            actual.gpr[0]
        } else {
            native_value
        };
        assert_eq!(checksum, self.kernel.checksum(self.nodes));
        self.check_data();
        scheduling::verify(self.cpu, tid);
        Sample {
            engine,
            phase,
            pass,
            ns,
            cpu_ns,
            checksum,
            cpu_before,
            cpu_after,
        }
    }
}
