//! 暂停对端接收，真实填满发送缓冲；不能以等待返回代替阻塞写。

use super::*;

#[test]
fn cancellation_interrupts_a_full_socket_with_detached_reply_writers() {
    let (server, client) = UnixStream::pair().unwrap();
    let (connected, accepted) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    // 对端认证后同步阻塞自己的 zruntime 线程，不再驱动接收任务，明确制造真实写端背压。
    let peer = std::thread::spawn(move || {
        zruntime::block_on(async {
            let client = zbus::connection::Builder::unix_stream(client)
                .p2p()
                .auth_mechanism(zbus::connection::AuthMechanism::External)
                .build()
                .await
                .unwrap();
            connected.send(client.clone()).unwrap();
            resumed.recv().unwrap();
            // 恢复驱动并读完已有数据，连接必须在 observer 仍存活时关闭。
            zruntime::SharedRuntime::current()
                .unwrap()
                .timeout(Duration::from_secs(5), client.closed())
                .await
                .expect("peer connection did not close");
        })
    });
    let observer = Pair::run(async {
        let server = ControlServer::start(
            server.into(),
            rustix::process::getuid().as_raw(),
            Arc::new(Table::default()),
            None,
        )
        .unwrap()
        .await
        .unwrap();
        let client: zbus::Connection = loop {
            if let Ok(client) = accepted.try_recv() {
                break client;
            }
            Pair::sleep(Duration::from_millis(1)).await;
        };
        rustix::net::sockopt::set_socket_send_buffer_size(&server.socket.0, 4096).unwrap();
        // 取消后仍持有同一 socket 的引用；只关闭原 owner 不能产生 EOF。
        let observer = rustix::io::fcntl_dupfd_cloexec(&server.socket.0, 0).unwrap();
        let blocked_connection = server.connection.clone();
        let payload = zbus::Message::signal(
            "/com/github/rosetta/Executor",
            "com.github.rosetta.ControlTest",
            "Backpressure",
        )
        .build(&vec![0u8; 65536])
        .unwrap();
        let mut pending_write = Box::pin(blocked_connection.send(&payload));
        futures_lite::future::race(
            async {
                server.run().await.unwrap();
                panic!("stalled peer must not complete before cancellation")
            },
            async {
                for _ in 0..100 {
                    let request =
                        zbus::Message::method_call("/com/github/rosetta/Executor", "Introspect")
                            .interface("org.freedesktop.DBus.Introspectable")
                            .build(&())
                            .unwrap();
                    client.send(&request).await.unwrap();
                }
                let started = std::time::Instant::now();
                loop {
                    let mut descriptors = [rustix::event::PollFd::new(
                        &observer,
                        rustix::event::PollFlags::OUT,
                    )];
                    rustix::event::poll(
                        &mut descriptors,
                        Some(&rustix::event::Timespec::default()),
                    )
                    .unwrap();
                    let ready = descriptors[0].revents();
                    assert!(
                        !ready.intersects(
                            rustix::event::PollFlags::ERR | rustix::event::PollFlags::HUP
                        )
                    );
                    if !ready.contains(rustix::event::PollFlags::OUT) {
                        break;
                    }
                    assert!(
                        started.elapsed() < Duration::from_secs(2),
                        "reply writer did not fill socket"
                    );
                    Pair::sleep(Duration::from_millis(1)).await;
                }
                // 保留一笔真正的 send future，不用 close 的异步等待猜测写锁。
                assert!(
                    futures_lite::future::poll_once(pending_write.as_mut())
                        .await
                        .is_none()
                );
            },
        )
        .await;
        // 此刻仍未恢复对端读；挂起发送必须因 owner 取消而失败，不能等
        // 读端腾出空间后再把正常完成误算成取消成功。
        assert!(pending_write.await.is_err());
        drop(blocked_connection);
        observer
    });
    resume.send(()).unwrap();
    peer.join().unwrap();
    drop(observer);
}
