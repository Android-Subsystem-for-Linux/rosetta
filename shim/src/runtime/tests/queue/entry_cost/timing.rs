//! 与 boundary_cost 同形 value/boundary 记录、首触和计时方法；无空循环扣除。
use super::*;

pub(super) struct Measurement {
    pub elapsed: Duration,
    pub checksum: u64,
    pub cpu_before: i32,
    pub cpu_after: i32,
}

impl Measurement {
    pub fn configured_cpu() -> i32 {
        let cpu: i32 = std::env::var("SHIM_BENCH_CPU")
            .expect("SHIM_BENCH_CPU is required")
            .parse()
            .expect("SHIM_BENCH_CPU must be a decimal CPU number");
        assert!(cpu >= 0);
        let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
        let allowed = status
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .unwrap()
            .trim();
        assert_eq!(allowed, cpu.to_string(), "pin to exactly SHIM_BENCH_CPU");
        Self::cpu(cpu);
        cpu
    }

    fn cpu(expected: i32) -> i32 {
        let actual = unsafe { libc::sched_getcpu() };
        assert!(actual >= 0, "sched_getcpu: {}", io::Error::last_os_error());
        assert_eq!(actual, expected, "timing batch left the pinned CPU");
        actual
    }
}

#[derive(Clone, Copy)]
struct Observation {
    value: u64,
    boundary: bool,
}

impl Probe<'_> {
    pub(super) fn batch(
        &self,
        layer: Layer,
        execution: &mut Option<ExecutionThread>,
        context: &mut Context<'_, '_>,
    ) -> Measurement {
        let mut output = vec![
            Observation {
                value: !SEED,
                boundary: false
            };
            REPETITIONS
        ];
        std::hint::black_box(&mut output);
        let call = Kernel::Nop.function();
        let cpu_before = Measurement::cpu(self.cpu);
        let started = Instant::now();
        // 层选择在循环外；不把逐调用的额外模式分派算给 Context。
        match layer {
            Layer::Native => {
                for value in &mut output {
                    value.value = unsafe { call(SEED, 0) };
                    value.boundary = true;
                }
            }
            Layer::Raw => {
                let execution = execution.as_mut().unwrap();
                let frame = context.frame_mut();
                for value in &mut output {
                    self.reset(frame);
                    value.boundary = matches!(
                        unsafe { execution.run(self.code, frame, self.base) },
                        Ok(Stop::Boundary(ExitKind::Fallthrough))
                    );
                    value.value = frame.gpr[0];
                }
            }
            Layer::ContextUnbound | Layer::ContextBound => {
                let execution = execution.as_mut().unwrap();
                for value in &mut output {
                    self.reset(context.frame_mut());
                    value.boundary = matches!(
                        unsafe {
                            context.execute(execution, self.code, self.base, self.control, None)
                        },
                        Ok(Stop::Boundary(ExitKind::Fallthrough))
                    );
                    value.value = context.frame().gpr[0];
                }
            }
        }
        let elapsed = started.elapsed();
        let cpu_after = Measurement::cpu(self.cpu);
        let mut checksum = 0u64;
        for (index, value) in output.into_iter().enumerate() {
            assert!(value.boundary, "unexpected result in call {index}");
            assert_eq!(value.value, SEED, "call {index}");
            checksum = checksum.wrapping_add(value.value);
        }
        assert_ne!(elapsed, Duration::ZERO);
        self.check_frame(layer, context.frame());
        Measurement {
            elapsed,
            checksum,
            cpu_before,
            cpu_after,
        }
    }

    fn check_frame(&self, layer: Layer, frame: &Frame) {
        assert_eq!(frame.isa(), Isa::A64);
        let mut expected = Frame::new(Isa::A64);
        expected.gpr[0] = SEED;
        expected.pc = if layer == Layer::Native {
            self.code.artifact().source().start()
        } else {
            self.code.artifact().source().end()
        };
        assert_eq!(protocol::visible_frame(frame.clone()), expected);
        assert_eq!(frame.tls[1..], [0; 3]);
        assert_eq!(frame.deferred, [0; 4]);
        assert_eq!((frame.host_sp, frame.entry), (0, 0));
    }
}
