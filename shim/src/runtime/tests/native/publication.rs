//! 已在另一核的 B 中原生等待，再发布 C；只提供晚发布的功能证据。
use super::*;
use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

impl Fixture {
    fn pin_current(cpu: usize) -> io::Result<()> {
        let mut mask = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        unsafe { libc::CPU_SET(cpu, &mut mask) };
        if unsafe { libc::sched_setaffinity(0, size_of_val(&mask), &mask) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn another_cpu(reader: usize) -> usize {
        let count = usize::try_from(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) }).unwrap();
        (0..count)
            .find(|&cpu| cpu != reader && Self::pin_current(cpu).is_ok())
            .expect("late-publication device probe requires two usable CPUs")
    }
}

#[test]
fn another_core_publishes_the_next_target_after_the_reader_has_entered_its_chain() {
    if Fixture::child(
        "publication::another_core_publishes_the_next_target_after_the_reader_has_entered_its_chain",
    ) {
        return;
    }
    const FLAGS: u64 = 0x1e000;
    let mut fixture = Fixture::new();
    unsafe {
        fixture.space.map([
            FLAGS,
            PAGE,
            (libc::PROT_READ | libc::PROT_WRITE) as u64,
            (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
            7,
            FLAGS,
        ])
    }
    .unwrap();
    let caller = fixture.publish(CALLER, &[Fixture::branch(CALLER, CALLEE, false)]);
    fixture.publish(
        CALLEE,
        &[
            0x889f_fe01, // STLR w1,[x16]: entered the already-linked B.
            0x88df_fe22, // LDAR w2,[x17]: C is not published until ready=1.
            0x34ff_ffe2, // CBZ w2, preceding LDAR.
            0xd61f_0260, // BR x19, the newly published C.
        ],
    );
    // Only guest source is prepared; C has no native bytes/header/cache slot.
    let artifact = fixture.artifact(REMOTE, &[0x9100_4400, SVC]); // ADD x0,#17.
    let mut input = fixture.input(CALLER);
    input.gpr[1] = 1;
    input.gpr[16] = FLAGS;
    input.gpr[17] = FLAGS + 4;
    input.gpr[19] = REMOTE;
    let mut expected = fixture.expected(&input, REMOTE + 8, ExitKind::Syscall, 4);
    expected.gpr[0] += 17;
    expected.gpr[2] = 1;
    let base = fixture.base();
    let started = unsafe { &*(fixture.space.host_address(FLAGS, 4).unwrap() as *const AtomicU32) };
    let ready =
        unsafe { &*(fixture.space.host_address(FLAGS + 4, 4).unwrap() as *const AtomicU32) };
    let reader_cpu = usize::try_from(unsafe { libc::sched_getcpu() }).unwrap();
    let writer_cpu = Fixture::another_cpu(reader_cpu);
    let before = fixture.cache.publication_epoch();
    let Fixture {
        arena,
        cache,
        owners,
        space,
        control,
        ..
    } = &mut fixture;
    std::thread::scope(|scope| {
        let native = &**cache;
        let control = &*control;
        let reader = scope.spawn(move || {
            Fixture::pin_current(reader_cpu).unwrap();
            assert_eq!(unsafe { libc::sched_getcpu() } as usize, reader_cpu);
            let mut execution = ExecutionThread::new().unwrap();
            let permit = control.enter().unwrap().unwrap();
            let mut actual = input;
            let stop = unsafe { execution.execute(&caller, &mut actual, base, None, Some(native)) }
                .unwrap();
            drop(permit);
            assert_eq!(stop, Stop::Boundary(ExitKind::Syscall));
            actual
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while started.load(Ordering::Acquire) != 1 {
            assert!(!reader.is_finished(), "reader returned before entering B");
            assert!(Instant::now() < deadline, "reader did not enter B");
            std::thread::yield_now();
        }
        assert_eq!(unsafe { libc::sched_getcpu() } as usize, writer_cpu);
        capture(&artifact);
        let target = Arc::new(arena.publish(Arc::new(artifact)).unwrap());
        native.record_publication();
        owners.push(Arc::clone(&target));
        let permit = control.enter().unwrap().unwrap();
        for segment in target.artifact().source().segments() {
            assert!(unsafe { space.matches_code(segment.start(), segment.bytes()) });
        }
        unsafe { native.admit(&target) };
        drop(permit);
        assert_eq!(native.publication_epoch(), before + 1);
        ready.store(1, Ordering::Release);
        assert_eq!(reader.join().unwrap(), expected);
    });
    eprintln!(
        "native late publication: reader CPU={reader_cpu}, writer CPU={writer_cpu}; entered B before C publication, one native run reaches C/SVC; functional cross-core evidence, not proof that removing ISB would fail"
    );
    drop(fixture);
    Fixture::complete();
}
