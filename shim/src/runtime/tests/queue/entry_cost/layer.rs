use super::*;
use std::os::fd::FromRawFd;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layer {
    Native,
    Raw,
    ContextUnbound,
    ContextBound,
}

impl Layer {
    pub const ALL: [Self; 4] = [
        Self::Native,
        Self::Raw,
        Self::ContextUnbound,
        Self::ContextBound,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Native => "native_cabi_nop",
            Self::Raw => "raw_run_unbound",
            Self::ContextUnbound => "context_execute_unbound",
            Self::ContextBound => "context_execute_bound_idle_pipe",
        }
    }

    pub fn bound(self) -> bool {
        self == Self::ContextBound
    }

    pub fn attach(self) -> (Option<ExecutionThread>, Option<OwnedFd>) {
        if self == Self::Native {
            return (None, None);
        }
        let mut execution = ExecutionThread::new().unwrap();
        let writer = if self.bound() {
            let mut fds = [-1; 2];
            assert_eq!(
                unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
                0
            );
            let (reader, writer) =
                unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
            execution.bind_interrupt(reader).unwrap();
            assert!(!execution.acknowledge_interrupt().unwrap());
            Some(writer)
        } else {
            None
        };
        (Some(execution), writer)
    }
}

impl Probe<'_> {
    pub(super) fn reset(&self, frame: &mut Frame) {
        // NOP 未改变其余架构字段；三个 engine 层逐次复位相同四字段。
        // PC 复位是 Context 合同的一部分，不能靠 raw.run 的内部复位掩盖。
        frame.gpr[0] = SEED;
        frame.gpr[1] = 0;
        frame.flags = 0;
        frame.pc = self.code.artifact().source().start();
    }

    pub(super) fn warmup(
        &self,
        layer: Layer,
        execution: &mut Option<ExecutionThread>,
        context: &mut Context<'_, '_>,
    ) {
        let call = Kernel::Nop.function();
        for _ in 0..REPETITIONS / 16 {
            self.reset(context.frame_mut());
            match layer {
                Layer::Native => assert_eq!(unsafe { call(SEED, 0) }, SEED),
                Layer::Raw => assert_eq!(
                    unsafe {
                        execution
                            .as_mut()
                            .unwrap()
                            .run(self.code, context.frame_mut(), self.base)
                    }
                    .unwrap(),
                    Stop::Boundary(ExitKind::Fallthrough)
                ),
                Layer::ContextUnbound | Layer::ContextBound => assert_eq!(
                    unsafe {
                        context.execute(
                            execution.as_mut().unwrap(),
                            self.code,
                            self.base,
                            self.control,
                            None,
                        )
                    }
                    .unwrap(),
                    Stop::Boundary(ExitKind::Fallthrough)
                ),
            }
            assert_eq!(context.frame().gpr[0], SEED);
        }
    }
}
