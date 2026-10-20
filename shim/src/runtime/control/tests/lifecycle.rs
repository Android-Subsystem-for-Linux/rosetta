use super::*;

#[test]
fn wrong_creator_uid_closes_the_transferred_endpoint() {
    let (server, mut client) = UnixStream::pair().unwrap();
    let uid = rustix::process::getuid().as_raw().wrapping_add(1);
    let result = futures_lite::future::block_on(ControlServer::start(
        server.into(),
        uid,
        Arc::new(Table::default()),
    ));
    assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::EACCES));
    use std::io::Read;
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
}

#[test]
fn cancelling_unfinished_handshake_closes_the_endpoint() {
    let (server, mut client) = UnixStream::pair().unwrap();
    futures_lite::future::block_on(async {
        futures_lite::future::race(
            async {
                let _ = ControlServer::start(
                    server.into(),
                    rustix::process::getuid().as_raw(),
                    Arc::new(Table::default()),
                )
                .await;
                panic!("peer has not started authentication")
            },
            async {
                async_io::Timer::after(Duration::from_millis(20)).await;
            },
        )
        .await;
    });
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    use std::io::Read;
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
}

#[test]
fn rejected_initial_push_terminates_service_and_closes_connection() {
    futures_lite::future::block_on(Pair::within(async {
        let Pair {
            server,
            client,
            frames,
            ..
        } = Pair::new(Reply::Reject).await;
        let error = server.run().await.unwrap_err();
        assert!(error.to_string().contains("injected rejection"));
        assert_eq!(frames.lock().unwrap().len(), 1);
        client.closed().await;
    }));
}

#[test]
fn cancelling_blocked_reverse_rpc_closes_connection() {
    futures_lite::future::block_on(Pair::within(async {
        let Pair {
            server,
            client,
            frames,
            mappings,
        } = Pair::new(Reply::Hold).await;
        futures_lite::future::race(
            async {
                server.run().await.unwrap();
                panic!("pending response must remain in flight")
            },
            async {
                Pair::first_frame(&frames).await;
                // 反向首报仍未回复时，正向 FD 交付及其回执也必须完成。
                let file =
                    rustix::fs::memfd_create(c"pending-duplex", rustix::fs::MemfdFlags::CLOEXEC)
                        .unwrap();
                let body = (
                    0u64,
                    1u64,
                    vec![(1u64, 0u32)],
                    vec![(42u64, 1u64)],
                    Vec::<u64>::new(),
                    Vec::<u64>::new(),
                    vec![zbus::zvariant::OwnedFd::from(file)],
                );
                let reply = client
                    .call_method(
                        None::<&str>,
                        "/com/github/rosetta/Executor",
                        Some("com.github.rosetta.ExecutorControl"),
                        "FilesUpdated",
                        &body,
                    )
                    .await
                    .unwrap();
                assert_eq!(reply.body().deserialize::<u64>().unwrap(), 1);
                assert_eq!(mappings.resource_count(), 1);
                assert!(mappings.get(42).is_ok());
            },
        )
        .await;
        client.closed().await;
    }));
}

#[test]
fn cancelling_idle_monitor_closes_connection() {
    futures_lite::future::block_on(Pair::within(async {
        let Pair {
            server,
            client,
            frames,
            ..
        } = Pair::new(Reply::Accept).await;
        futures_lite::future::race(
            async {
                server.run().await.unwrap();
                panic!("idle service must remain alive")
            },
            async {
                Pair::first_frame(&frames).await;
                // 给已接受的首报完成往返；仍处于下一次常规采样以前。
                async_io::Timer::after(Duration::from_millis(100)).await;
                assert_eq!(frames.lock().unwrap().len(), 1);
            },
        )
        .await;
        client.closed().await;
    }));
}

#[test]
fn blocked_initial_push_times_out_and_closes_connection() {
    futures_lite::future::block_on(Pair::within(async {
        let Pair { server, client, .. } = Pair::new(Reply::Hold).await;
        assert_eq!(
            server.run().await.unwrap_err().raw_os_error(),
            Some(libc::ETIMEDOUT)
        );
        client.closed().await;
    }));
}
