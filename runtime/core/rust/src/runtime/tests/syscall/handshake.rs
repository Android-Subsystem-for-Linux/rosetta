use super::*;
use std::sync::mpsc;

#[test]
fn shared_aliases_preserve_all_payload_fields_and_response_before_wait() {
    if Fixture::child(
        "handshake::shared_aliases_preserve_all_payload_fields_and_response_before_wait",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    {
        let message = fixture.message().unwrap();
        let peer = fixture.peer;
        let stop = RunControl::default();
        // 暂停 guest 执行时，双页辅助服务仍须完成原请求及回复握手。
        let suspension = stop.suspend(|| Ok(())).unwrap();
        let cases = [
            (
                0xf0ed_a3b2_4455_6677,
                [1, 2, 3, 4, 5, 6],
                -i64::from(libc::EBADF),
            ),
            (0, [0, u64::MAX, 0x1234, 0xdead_beef, 0, 0], 0x3917),
        ];
        thread::scope(|scope| {
            let (seen_tx, seen_rx) = mpsc::channel();
            let message_ref = &message;
            let stop_ref = &stop;
            let worker = scope.spawn(move || unsafe {
                message_ref.serve(stop_ref, |number, arguments| {
                    let index = cases
                        .iter()
                        .position(|case| (case.0, case.1) == (number, arguments));
                    let index =
                        index.expect("the exact six fields must survive the real shared protocol");
                    seen_tx.send((number, arguments)).unwrap();
                    Ok(cases[index].2)
                })
            });
            for (number, arguments, result) in cases {
                let sequence = peer.publish(number, arguments);
                assert_eq!(
                    seen_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                    (number, arguments)
                );
                // Sentry 故意尚未 WAIT：ret 已可见时，服务不能只 wake 一次就遗失回复。
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while peer.result().load(Ordering::Acquire) != result as u64 {
                    assert!(std::time::Instant::now() < deadline);
                    thread::yield_now();
                }
                thread::sleep(Duration::from_millis(5));
                assert_eq!(
                    peer.wait(sequence, Duration::from_secs(2)).unwrap(),
                    result as u64
                );
            }
            stop.request_stop().unwrap();
            while !worker.is_finished() {
                message.wake_for_shutdown().unwrap();
                thread::yield_now();
            }
            worker.join().unwrap().unwrap();
        });
        suspension.resume().unwrap();
        assert!(stop.is_stopping());
        assert_eq!(peer.req_seq().load(Ordering::Acquire), 2);
    }
    drop(fixture);
    Fixture::complete();
}
