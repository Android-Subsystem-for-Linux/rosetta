use super::*;

#[test]
fn large_coalesced_backlog_reaches_eof_without_another_edge() {
    if Fixture::child("backlog::large_coalesced_backlog_reaches_eof_without_another_edge") {
        return;
    }
    drain_closed(false);
    Fixture::complete();
}

#[test]
fn short_packet_backlog_reaches_eof_without_another_edge() {
    if Fixture::child("backlog::short_packet_backlog_reaches_eof_without_another_edge") {
        return;
    }
    drain_closed(true);
    Fixture::complete();
}

fn drain_closed(packet: bool) {
    let (reader, writer, capacity) = Fixture::pipe(packet);
    let raw = reader.as_raw_fd();
    let mut execution = ExecutionThread::new().unwrap();
    execution.bind_interrupt(reader).unwrap();
    assert!(!execution.acknowledge_interrupt().unwrap());
    let blocked = Blocked::new();
    let queued = if packet {
        for byte in 1..=4 {
            Fixture::write(&writer, &[byte]);
        }
        4
    } else {
        Fixture::write(&writer, &[0x5a; 12289]);
        12289
    };
    assert_eq!(Fixture::unread(raw), queued);
    drop(writer);
    assert!(Blocked::pending(), "write/close must queue real SIGCHLD");
    drop(blocked); // 内核在恢复unblocked mask后递送已合并的同一标准信号。
    assert!(!Blocked::pending());
    let after_handler = Fixture::unread(raw);
    let expected = if packet { 3 } else { 8193 };
    assert_eq!(after_handler, expected, "one bounded handler batch");
    let mut trace = Vec::new();
    let mut terminal = false;
    for attempt in 1..=8 {
        let before = Fixture::unread(raw);
        match execution.acknowledge_interrupt() {
            Ok(received) => {
                let after = Fixture::unread(raw);
                trace.push((attempt, before, after));
                assert!(
                    received,
                    "unconfirmed backlog must remain pending: {trace:?}"
                );
                assert!(after < before, "ack must consume a bounded nonempty batch");
                assert!(before - after <= 4096);
                if packet {
                    assert_eq!(before - after, 1, "one short packet per read");
                }
            }
            Err(error) => {
                assert_eq!(before, 0, "EOF must follow all queued data");
                assert_eq!(error.raw_os_error(), Some(libc::EPIPE));
                terminal = true;
                break;
            }
        }
    }
    eprintln!(
        "control-drain packet={packet} capacity={capacity} queued={queued} after_handler={after_handler} ack_batches={trace:?} eof={terminal}"
    );
    assert!(
        terminal,
        "bounded ack calls must eventually expose final EOF"
    );
    assert_eq!(trace.len(), 3);
    assert_eq!(
        execution
            .acknowledge_interrupt()
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EPIPE),
        "transport failure remains observable"
    );
    drop(execution); // raw reader borrow ends here; no query occurs afterwards。
}
