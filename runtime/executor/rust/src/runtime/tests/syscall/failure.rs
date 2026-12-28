use super::*;

#[test]
fn dispatch_failure_keeps_the_reply_uncompleted_and_preserves_the_owner() {
    if Fixture::child(
        "failure::dispatch_failure_keeps_the_reply_uncompleted_and_preserves_the_owner",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    {
        let message = fixture.message().unwrap();
        let peer = fixture.peer;
        let stop = RunControl::default();
        thread::scope(|scope| {
            let worker = scope.spawn(|| unsafe {
                message.serve(&stop, |number, arguments| {
                    assert_eq!((number, arguments), (71, [83; 6]));
                    Err(io::Error::from_raw_os_error(libc::EIO))
                })
            });
            let sequence = peer.publish(71, [83; 6]);
            let error = worker.join().unwrap().unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::EIO));
            stop.request_stop().unwrap();
            assert_eq!(message.wake_for_shutdown().unwrap(), 0);
            // 本测试没有产品死亡观察者；等待超时明确表示请求仍未完成，
            // 不能把服务返回错误冒充 Sentry 已收到取消。仅诊断使用 deadline。
            assert_eq!(
                peer.wait(sequence, Duration::from_millis(20))
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::ETIMEDOUT)
            );
        });
        assert_eq!(peer.result().load(Ordering::Acquire), SENTINEL);
        assert_eq!(peer.req_seq().load(Ordering::Acquire), 1);
        assert!(fixture.space.mapping(STUB).unwrap().is_some());
        assert!(fixture.space.mapping(STUB + ALIGN).unwrap().is_some());
    }
    drop(fixture);
    Fixture::complete();
}
