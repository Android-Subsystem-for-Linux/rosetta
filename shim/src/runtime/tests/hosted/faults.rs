use super::*;
use linux_raw_sys::general as linux;

#[test]
fn truncated_exec_backing_returns_real_sigbus_and_virtual_fetch_faults_keep_the_frame() {
    if Fixture::child(
        "faults::truncated_exec_backing_returns_real_sigbus_and_virtual_fetch_faults_keep_the_frame",
    ) {
        return;
    }
    let mut fixture = Fixture::new(CAPACITY);
    let tid = fixture.start();
    let truncated = 0xb000;
    let unmapped = 0xd000;
    let no_execute = 0xf000;
    fixture.map(truncated, PAGE, RX, 11, 0, false);
    fixture.map(no_execute, PAGE, libc::PROT_READ, 3, CODE_FILE, false);
    // 真实 TC.Interrupt 在发布前已存在，不能先把尚未执行的取码错误回交。
    let interrupted = Fixture::frame(unmapped);
    fixture.enqueue(&interrupted, true);
    assert_eq!(
        fixture.completed(Duration::from_secs(3)),
        SYSMSG__CONTEXT_STATE_FAULT
    );
    assert_eq!(
        fixture.tc_read::<i64>(THREAD_CONTEXT_SIGNO_OFFSET),
        i64::from(libc::SIGCHLD)
    );
    assert_eq!(
        fixture
            .tc_word(THREAD_CONTEXT_INTERRUPT_OFFSET)
            .load(Ordering::Acquire),
        0
    );
    assert_eq!(fixture.read_frame(), interrupted);
    // 截短的是外部真实 backing；其 EXEC VMA 仍存在。Sentry 自己不再读 extra alias。
    rustix::fs::ftruncate(&fixture.extra.fd, 0).unwrap();
    for (pc, signal, code, fsc) in [
        (truncated, libc::SIGBUS, linux::BUS_ADRERR as i32, None),
        (
            truncated + 128,
            libc::SIGBUS,
            linux::BUS_ADRERR as i32,
            None,
        ),
        (
            unmapped,
            libc::SIGSEGV,
            linux::SEGV_MAPERR as i32,
            Some(0x7u64),
        ),
        (
            no_execute,
            libc::SIGSEGV,
            linux::SEGV_ACCERR as i32,
            Some(0xfu64),
        ),
    ] {
        let input = Fixture::frame(pc);
        fixture.enqueue(&input, false);
        assert_eq!(
            fixture.completed(Duration::from_secs(3)),
            SYSMSG__CONTEXT_STATE_FAULT
        );
        assert_eq!(
            fixture.read_frame(),
            input,
            "fetch at {pc:#x} cannot overwrite the real guest Frame with the temporary reader Frame"
        );
        assert_eq!(
            fixture.tc_read::<i64>(THREAD_CONTEXT_SIGNO_OFFSET),
            i64::from(signal)
        );
        assert_eq!(
            fixture.tc_read::<i32>(THREAD_CONTEXT_SIGNAL_INFO__SIGNO_OFFSET),
            signal
        );
        assert_eq!(
            fixture.tc_read::<i32>(THREAD_CONTEXT_SIGNAL_INFO__CODE_OFFSET),
            code
        );
        assert_eq!(
            fixture.tc_read::<u64>(THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET),
            pc
        );
        if let Some(fsc) = fsc {
            let syndrome = fixture.tc_read::<u64>(THREAD_CONTEXT_SIG_ERROR_OFFSET);
            assert_eq!(
                (syndrome >> 26) & 0x3f,
                0x20,
                "virtual lower-EL instruction abort"
            );
            assert_eq!(syndrome & 0x3f, fsc);
        }
    }
    fixture.executor.close().unwrap();
    fixture.stopped_counts();
    fixture.finish(Some(tid));
    eprintln!(
        "Hosted: real truncated EXEC backing -> SIGBUS/BUS_ADRERR at page start and later entry; absent/non-EXEC -> virtual IABT; four full guest Frames unchanged; actual close/join"
    );
    Fixture::complete();
}
