//! 排他原子必须排空真正的A64/x64无限循环，不依赖测试控制者另行唤醒。
use super::*;
use execution::CASES;

#[repr(align(64))]
struct Memory([AtomicU64; 8]);

#[test]
fn cross_boundary_rmw_quiesces_marked_native_sessions() {
    if Fixture::child("atomic::cross_boundary_rmw_quiesces_marked_native_sessions") {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let descriptors = Fixture::descriptors();
    for case in CASES {
        let memory = Arc::new(Memory(std::array::from_fn(|_| AtomicU64::new(0))));
        let base = Arc::as_ptr(&memory) as u64;
        let code = executable(case.isa, case.source);
        let input = case.initial();
        let mut expected = input.clone();
        expected.window_base = base;
        expected.pc = case.loop_pc;
        let (ready, receive) = mpsc::sync_channel(0);
        let peer_memory = Arc::clone(&memory);
        let worker = thread::spawn(move || {
            Fixture::set_blocked(libc::SIGCHLD, true);
            let (mut execution, wake) = ExecutionThread::new_with_wake().unwrap();
            ready.send(wake).unwrap();
            let mut state = input;
            // SAFETY: peer只向保持存活的对齐原子字写1，随后B.self；私有排他通知负责停止它。
            let stop =
                unsafe { execution.run(&code, &mut state, Arc::as_ptr(&peer_memory) as u64) }
                    .unwrap();
            assert_eq!(stop, Stop::Interrupted);
            assert!(execution.acknowledge_interrupt().unwrap());
            drop(execution);
            assert!(Fixture::blocked(libc::SIGCHLD));
            state
        });
        let wake = receive.recv_timeout(Duration::from_secs(3)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while memory.0[0].load(Ordering::Acquire) != 1 {
            assert!(Instant::now() < deadline && !worker.is_finished());
            thread::yield_now();
        }
        assert!(!worker.is_finished());
        let atomic = executable(Isa::X64, &[0xf0, 0x48, 0x0f, 0xc1, 0x13]);
        let mut state = frame(Isa::X64);
        state.gpr[2] = 1;
        state.gpr[3] = 15;
        state.flags = 0x202;
        let mut execution = ExecutionThread::new().unwrap();
        // SAFETY: 地址15..23属于64字节共享窗口；排他运行排空peer后才写入该范围。
        assert_eq!(
            unsafe { execution.run(&atomic, &mut state, base) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.gpr[2], 0);
        assert_eq!(state.flags, 0x202);
        assert_eq!(worker.join().unwrap(), expected);
        // SAFETY: 所有guest已停下，无并发访问；范围位于持有的64字节窗口内。
        assert_eq!(unsafe { ((base + 15) as *const u64).read_unaligned() }, 1);
        assert_eq!(wake.notify().unwrap_err().raw_os_error(), Some(libc::EPIPE));
        drop((execution, wake));
        assert_eq!(
            Fixture::descriptors(),
            descriptors,
            "private and caller-owned wake FDs must retire"
        );
        Fixture::assert_callbacks(0, 0);
    }
    drop(fixture);
    Fixture::complete();
}
