//! 两路使用相同小型观测记录；输入复位和结果分类仍计时，不是裸汇编成本。
//! 初始化、首触页、检查、checksum 与导出均在计时外。

use super::*;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(in crate::runtime::tests) struct Measurement {
    pub(super) elapsed: Duration,
    pub(super) checksum: u64,
    pub(super) cpu_before: i32,
    pub(super) cpu_after: i32,
}

impl Measurement {
    pub(in crate::runtime::tests) fn cpu(expected: i32) -> i32 {
        // SAFETY: sched_getcpu 无指针参数，也不改变当前线程状态。
        let current = unsafe { libc::sched_getcpu() };
        assert!(
            current >= 0,
            "sched_getcpu failed: {}",
            io::Error::last_os_error()
        );
        assert_eq!(
            current, expected,
            "timing batch must stay on the pinned CPU"
        );
        current
    }
}

#[derive(Clone, Copy)]
struct Observation {
    value: u64,
    boundary: bool,
}

impl Case<'_> {
    fn observations(&self) -> Vec<Observation> {
        let mut output = vec![
            Observation {
                value: !SEED,
                boundary: false
            };
            self.repetitions
        ];
        // 非零初值避免共享零页推迟实际写入；black_box 保留整个初始化。
        // 两路在相同位置、相同形态完成首触，不把大 Result 写流量算给 engine。
        std::hint::black_box(&mut output);
        output
    }

    fn check_observations(&self, output: Vec<Observation>) -> u64 {
        let mut checksum = 0u64;
        for (index, value) in output.into_iter().enumerate() {
            assert!(
                value.boundary,
                "unexpected boundary/fault/error in sample call {index}"
            );
            assert_eq!(value.value, self.expected());
            checksum = checksum.wrapping_add(value.value);
        }
        checksum
    }

    pub(super) fn native_batch(&self, expected_cpu: i32) -> Measurement {
        let call = self.kernel.function();
        let mut output = self.observations();
        let cpu_before = Measurement::cpu(expected_cpu);
        let started = Instant::now();
        for value in &mut output {
            // SAFETY: 常驻汇编核只操作参数寄存器；循环输入计数为正。
            value.value = unsafe { call(SEED, self.count) };
            value.boundary = true;
        }
        let elapsed = started.elapsed();
        let cpu_after = Measurement::cpu(expected_cpu);
        Measurement {
            elapsed,
            checksum: self.check_observations(output),
            cpu_before,
            cpu_after,
        }
    }

    pub(super) fn engine_batch(
        &self,
        thread: &mut ExecutionThread,
        frame: &mut Frame,
        base: u64,
        expected_cpu: i32,
    ) -> Measurement {
        // ISA 与 flags 输入选择在计时外完成，计时内仍逐次复位真实 API 输入。
        let input_flags = self.input_flags();
        let mut output = self.observations();
        let cpu_before = Measurement::cpu(expected_cpu);
        let started = Instant::now();
        for value in &mut output {
            frame.gpr[0] = SEED;
            frame.gpr[1] = self.count;
            frame.flags = input_flags;
            // SAFETY: 代码和Frame在批次内存活，窗口不变化，两种核均有限且不访存。
            value.boundary = matches!(
                unsafe { thread.run(self.executable, frame, base) },
                Ok(Stop::Boundary(ExitKind::Fallthrough))
            );
            value.value = frame.gpr[0];
        }
        let elapsed = started.elapsed();
        let cpu_after = Measurement::cpu(expected_cpu);
        let checksum = self.check_observations(output);
        assert_eq!(frame.pc, self.executable.artifact().source().end());
        assert_eq!(
            frame.gpr[1],
            if self.kernel == Kernel::Loop {
                0
            } else {
                self.count
            }
        );
        let registers = match self.isa() {
            Isa::A64 => 31,
            Isa::X64 => 16,
        };
        assert!(frame.gpr[2..registers].iter().all(|value| *value == 0));
        assert_eq!(
            frame.flags,
            match (self.kernel, self.isa()) {
                (Kernel::Loop, Isa::A64) => 0x6000_0000,
                (Kernel::Loop, Isa::X64) => input_flags | 0x44,
                (Kernel::Nop, _) => input_flags,
            }
        );
        assert_eq!(frame.sp, 0);
        assert_eq!(frame.q, [[0; 16]; 32]);
        assert_eq!(frame.tls, [0; 4]);
        assert_eq!(frame.deferred, [0; 4]);
        assert_eq!((frame.fpcr, frame.fpsr), (0, 0));
        Measurement {
            elapsed,
            checksum,
            cpu_before,
            cpu_after,
        }
    }
}
