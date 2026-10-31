//! 晚发布只在真正进入初始 guest 之后发生；执行仍走唯一 runtime 入口。
use super::*;

impl Program {
    pub(super) fn execute(
        &mut self,
        fixture: &mut Fixture,
        code: &Executable,
        current: &mut Frame,
        message: &AtomicU32,
        trace_first: bool,
    ) -> Stop {
        let late = self.late.take();
        let base = fixture.base();
        let Fixture {
            thread,
            control,
            tables,
            arena,
            owners,
            space,
            ..
        } = fixture;
        let native = &*tables;
        let control = &*control;
        let mut invoke = || {
            let permit = control.enter().unwrap().unwrap();
            if trace_first {
                // Single-step traps clear the exclusive monitor. All Arc,
                // publisher-spawn and RwLock LL/SC operations must finish before
                // stopping; the remaining valid entry path has no LL/SC.
                ptrace::request(api::PTRACE_TRACEME, 0, 0, 0).unwrap();
                assert_eq!(
                    unsafe {
                        libc::syscall(
                            libc::SYS_tgkill,
                            libc::getpid(),
                            libc::syscall(libc::SYS_gettid),
                            libc::SIGSTOP,
                        )
                    },
                    0
                );
            }
            let stopped =
                unsafe { thread.execute(code, current, base, Some(message), Some(native)) }
                    .unwrap();
            drop(permit);
            stopped
        };
        let Some(artifact) = late else {
            return invoke();
        };
        let space = &*space;
        let (started, ready) = Self::flags(space);
        std::thread::scope(|scope| {
            let publisher = scope.spawn(move || {
                // matches_code's source-fault ABI requires a registration on
                // this publisher thread too. It never receives the control pipe.
                let _registration = ExecutionThread::new().unwrap();
                let deadline = Instant::now() + Duration::from_secs(10);
                while started.load(Ordering::Acquire) != 1 {
                    assert!(
                        Instant::now() < deadline,
                        "guest never reached publication marker"
                    );
                    std::thread::yield_now();
                }
                capture(&artifact);
                let target = arena.publish(Arc::new(artifact)).unwrap();
                owners.push(Arc::clone(&target));
                let permit = control.enter().unwrap().unwrap();
                for segment in target.artifact().source().segments() {
                    assert!(unsafe { space.matches_code(segment.start(), segment.bytes()) });
                }
                native
                    .insert(Isa::A64, target.artifact().entry(), target.native_entry())
                    .unwrap();
                drop(permit);
                ready.store(1, Ordering::Release);
            });
            let stopped = invoke();
            publisher.join().unwrap();
            stopped
        })
    }
}
