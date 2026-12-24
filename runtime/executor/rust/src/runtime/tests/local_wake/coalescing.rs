use super::*;

#[test]
fn coalesced_local_and_external_notices_drain_both_sources_and_keep_birth_mask() {
    if Fixture::child(
        "coalescing::coalesced_local_and_external_notices_drain_both_sources_and_keep_birth_mask",
    ) {
        return;
    }
    let fixture = Fixture::new();
    Fixture::warm();
    let before = Fixture::descriptors();
    for local_first in [true, false] {
        Fixture::set_blocked(libc::SIGCHLD, true);
        let (mut execution, wake) = ExecutionThread::new_with_wake().unwrap();
        let local = Fixture::local_reader(&before);
        assert!(!Fixture::blocked(libc::SIGCHLD));
        let (reader, writer) = Fixture::pipe();
        let external = reader.as_raw_fd();
        execution.bind_interrupt(reader).unwrap();
        assert!(!Fixture::blocked(libc::SIGCHLD));
        assert!(!execution.acknowledge_interrupt().unwrap());
        Fixture::set_blocked(libc::SIGCHLD, true);
        if local_first {
            wake.notify().unwrap();
        }
        for byte in 1..=4 {
            assert_eq!(rustix::io::write(&writer, &[byte]).unwrap(), 1);
        }
        if !local_first {
            wake.notify().unwrap();
        }
        assert!(
            Fixture::pending(),
            "both sources share one pending standard signal"
        );
        assert_eq!(Fixture::unread(local), 1);
        assert_eq!(Fixture::unread(external), 4);
        Fixture::set_blocked(libc::SIGCHLD, false);
        assert!(!Fixture::pending());
        assert_eq!(
            Fixture::unread(local),
            0,
            "handler must also read local source"
        );
        assert_eq!(
            Fixture::unread(external),
            3,
            "exactly one bounded packet read"
        );
        let mut remaining = Vec::new();
        for _ in 0..4 {
            assert!(execution.acknowledge_interrupt().unwrap());
            remaining.push(Fixture::unread(external));
        }
        assert_eq!(remaining, [2, 1, 0, 0]);
        for _ in 0..3 {
            assert!(!execution.acknowledge_interrupt().unwrap());
        }
        let finite = executable(Isa::A64, &0xd503_201fu32.to_le_bytes());
        let mut state = frame(Isa::A64);
        assert_eq!(
            unsafe { execution.run(&finite, &mut state, 0) }.unwrap(),
            Stop::Boundary(ExitKind::Fallthrough)
        );
        assert_eq!(state.pc, 0x1004);
        drop(execution);
        assert!(
            Fixture::blocked(libc::SIGCHLD),
            "later external bind must not replace the original blocked birth mask"
        );
        assert_eq!(wake.notify().unwrap_err().raw_os_error(), Some(libc::EPIPE));
        drop(wake);
        drop(writer);
        assert_eq!(Fixture::descriptors(), before);
        Fixture::assert_callbacks(0, 0);
        eprintln!(
            "local-wake coalesced local_first={local_first}: local 1->0, external 4->3->{remaining:?}; quiet ack and finite reentry; Drop CHLD blocked"
        );
    }
    assert!(!Fixture::pending());
    drop(fixture);
    Fixture::complete();
}
