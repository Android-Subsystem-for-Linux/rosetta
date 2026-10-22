//! 暂停对端接收，真实填满发送缓冲；不能以等待返回代替阻塞写。

use super::*;
use futures_lite::StreamExt;

#[test]
fn cancellation_interrupts_a_full_socket_with_detached_reply_writers() {
    futures_lite::future::block_on(Pair::within(async {
        let (server, client) = UnixStream::pair().unwrap();
        let client = zbus::connection::Builder::async_io_unix_stream(client)
            .p2p()
            .auth_mechanism(zbus::AuthMechanism::External)
            // 认证后不驱动接收任务，明确制造真实写端背压。
            .internal_executor(false);
        let (server, client) = futures_lite::future::zip(
            ControlServer::start(
                server.into(),
                rustix::process::getuid().as_raw(),
                Arc::new(Table::default()),
            )
            .unwrap(),
            client.build(),
        )
        .await;
        let server = server.unwrap();
        let client = client.unwrap();
        rustix::net::sockopt::set_socket_send_buffer_size(&server.socket.0, 4096).unwrap();
        // 取消后仍持有同一 socket 的引用；只关闭原 owner 不能产生 EOF。
        let observer = rustix::io::fcntl_dupfd_cloexec(&server.socket.0, 0).unwrap();
        let blocked_connection = server.connection.clone();
        let payload = zbus::Message::signal(
            "/com/github/rosetta/Executor",
            "com.github.rosetta.ControlTest",
            "Backpressure",
        )
        .unwrap()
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
                            .unwrap()
                            .interface("org.freedesktop.DBus.Introspectable")
                            .unwrap()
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
                        eprintln!("control cancellation: socket write buffer is not writable");
                        break;
                    }
                    assert!(
                        started.elapsed() < Duration::from_secs(2),
                        "reply writer did not fill socket"
                    );
                    async_io::Timer::after(Duration::from_millis(1)).await;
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
        // 恢复驱动并读完已有数据，连接必须在 observer 仍存活时关闭。
        let mut messages = zbus::MessageStream::from(&client);
        futures_lite::future::race(async { while messages.next().await.is_some() {} }, async {
            loop {
                client.executor().tick().await;
            }
        })
        .await;
        assert!(client.is_closed());
        drop(observer);
        drop(blocked_connection);
    }));
}
