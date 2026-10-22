mod read_fault;

use super::*;
use read_fault::ReadFault;

#[test]
fn idle_local_wake_never_reads_on_ack_or_entry_but_real_notice_keeps_read_errno() {
    if Fixture::child(
        "quiet::idle_local_wake_never_reads_on_ack_or_entry_but_real_notice_keeps_read_errno",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    Fixture::set_blocked(libc::SIGCHLD, true);
    let (mut execution, wake) = ExecutionThread::new_with_wake().unwrap();
    let local = Fixture::local_reader(&before);
    assert!(!execution.acknowledge_interrupt().unwrap());
    let finite = executable(Isa::A64, &0xd503_201fu32.to_le_bytes());
    ReadFault::install(local); // 实际内核拒绝且只拒绝此 reader 的 read。
    for _ in 0..8 {
        assert!(!execution.acknowledge_interrupt().unwrap());
    }
    let mut state = frame(Isa::A64);
    let mut expected = state.clone();
    expected.pc = 0x1004;
    expected.exit = ExitKind::Fallthrough.encode(0);
    assert_eq!(
        unsafe { execution.run(&finite, &mut state, 0) }.unwrap(),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    assert_eq!(
        state, expected,
        "quiet entry preserves the complete supported Frame"
    );
    wake.notify().unwrap();
    // 这里 run 本身不读控制 FD；先从 run 得到 EIO，证明真实 signal
    // handler 已保存错误，不能由后续 ack 才制造这个证据。
    let error = unsafe { execution.run(&finite, &mut state, 0) }.unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EIO));
    for _ in 0..3 {
        assert_eq!(
            execution
                .acknowledge_interrupt()
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EIO)
        );
    }
    drop(execution);
    assert!(Fixture::blocked(libc::SIGCHLD));
    assert_eq!(wake.notify().unwrap_err().raw_os_error(), Some(libc::EPIPE));
    drop(wake);
    Fixture::assert_callbacks(0, 0);
    eprintln!(
        "local-wake targeted read=EIO; quiet ack=8 and finite entry succeeded; real notice -> sticky run/ack EIO; Drop blocked and late EPIPE"
    );
    drop(fixture);
    Fixture::complete();
}
