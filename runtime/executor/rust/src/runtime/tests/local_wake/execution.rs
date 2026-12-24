use super::*;
use crate::{
    backend::Compiler,
    recovery::Pc,
    runtime::{Arena, tests::target},
    source::Source,
    state::Frame,
};

#[repr(align(64))]
struct Marker(AtomicU64);

pub(super) struct Case {
    pub isa: Isa,
    pub source: &'static [u8],
    pub loop_pc: u64,
}

pub(super) const CASES: [Case; 2] = [
    Case {
        isa: Isa::A64,
        source: &[0x01, 0x00, 0x00, 0xf9, 0x00, 0x00, 0x00, 0x14], // str x1,[x0]; b .
        loop_pc: 0x1004,
    },
    Case {
        isa: Isa::X64,
        source: &[0x48, 0x89, 0x08, 0xeb, 0xfe], // mov [rax],rcx; jmp .
        loop_pc: 0x1003,
    },
];

impl Case {
    fn execute(&self) {
        let artifact = Compiler::compile(
            Source::new(self.isa, 0x1000, self.source).unwrap(),
            target(),
        )
        .unwrap();
        assert_eq!(artifact.instruction_count(), 2);
        let code = Arena::new(65536).unwrap().publish(&artifact).unwrap();
        let recovery = code.decode_recovery().unwrap();
        assert!(
            recovery
                .state_points()
                .iter()
                .any(|point| point.pc == Pc::Guest(self.loop_pc))
        );
        assert!(
            code.code_bytes()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|word| *word == 0x1400_0000u32.to_le_bytes()),
            "the final A64 contains a real B.self, not a finite substitute"
        );
        let marker = Arc::new(Marker(AtomicU64::new(0)));
        let stopping = Arc::new(AtomicBool::new(false));
        let mut expected = self.initial();
        let input = expected.clone();
        expected.pc = self.loop_pc;
        expected.window_base = Arc::as_ptr(&marker) as u64;
        let (ready, receive) = mpsc::sync_channel(0);
        let run_marker = Arc::clone(&marker);
        let requested = Arc::clone(&stopping);
        let worker = thread::spawn(move || {
            Fixture::set_blocked(libc::SIGCHLD, true);
            let (mut execution, wake) = ExecutionThread::new_with_wake().unwrap();
            assert!(!Fixture::blocked(libc::SIGCHLD));
            assert!(!execution.acknowledge_interrupt().unwrap());
            ready.send(wake).unwrap();
            let mut state = input;
            // 唯一 guest 访存是对对齐、保持存活的一个 u64 写入；其余为
            // B.self。真正退出依赖下面 controller 的通知，外层 child 限时。
            let result =
                unsafe { execution.run(&code, &mut state, Arc::as_ptr(&run_marker) as u64) };
            assert!(requested.load(Ordering::Acquire));
            drop(execution);
            assert!(Fixture::blocked(libc::SIGCHLD));
            (result, state)
        });
        let wake = receive.recv_timeout(Duration::from_secs(3)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while marker.0.load(Ordering::Acquire) != 1 {
            assert!(Instant::now() < deadline, "guest never stored its marker");
            assert!(!worker.is_finished(), "guest exited before notification");
            thread::yield_now();
        }
        assert!(
            !worker.is_finished(),
            "a marked infinite guest must still be running"
        );
        stopping.store(true, Ordering::Release);
        let sent = Fixture::notify_until_finished(&wake, &worker);
        let (result, actual) = worker.join().unwrap();
        assert!(sent > 0);
        assert_eq!(result.unwrap(), Stop::Interrupted);
        assert_eq!(
            actual, expected,
            "{:?} complete supported Frame/PC",
            self.isa
        );
        assert_eq!(marker.0.load(Ordering::Acquire), 1);
        assert_eq!(wake.notify().unwrap_err().raw_os_error(), Some(libc::EPIPE));
        drop(wake);
        Fixture::assert_callbacks(0, 0);
        eprintln!(
            "local-wake {:?}: guest marker=1; notifications={sent}; Interrupted PC={:#x}; actual join and late EPIPE",
            self.isa, actual.pc
        );
    }

    pub(super) fn initial(&self) -> Frame {
        let mut state = frame(self.isa);
        state.pc = 0x1000;
        state.gpr[0] = 0;
        state.gpr[1] = 1;
        state.flags = if self.isa == Isa::A64 {
            0xb000_1000
        } else {
            0x246
        };
        state.fpcr = 0x0040_0000;
        state.fpsr = 0x0800_0000;
        state
    }
}

#[test]
fn marked_infinite_a64_and_x64_guests_are_interrupted_and_join_with_full_state() {
    if Fixture::child(
        "execution::marked_infinite_a64_and_x64_guests_are_interrupted_and_join_with_full_state",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    for case in CASES {
        case.execute();
        assert_eq!(
            Fixture::descriptors(),
            before,
            "all pair FDs released after join"
        );
    }
    drop(fixture);
    Fixture::complete();
}
