//! 既定 ExecutorControl P2P 服务。连接与监测属于同一次服务任务。
#![forbid(unsafe_code)]

mod interface;
mod pressure;

use super::files::Table;
use pressure::{PressureMonitor, PressureWake};
use std::{future::Future, io, os::fd::OwnedFd, sync::Arc, time::Duration};

pub struct ControlServer {
    socket: ShutdownSocket,
    connection: zbus::Connection,
    monitor: PressureMonitor,
}

/// 保留一个取消用的 FD 引用。丢弃握手或服务 future 也会 shutdown，
/// 使 zbus 在途写与驱动线程可退出，不依赖异步 Drop 或最后一个 Arc。
struct ShutdownSocket(OwnedFd);

impl Drop for ShutdownSocket {
    fn drop(&mut self) {
        let _ = rustix::net::shutdown(&self.0, rustix::net::Shutdown::Both);
    }
}

impl ControlServer {
    /// 同步接管并核对端点，返回异步握手；Ready 前即可拒绝非法 FD/UID。
    /// 握手必须与 Sentry 的 OpenFD 并行，不能阻塞地址空间构造。
    pub fn start(
        fd: OwnedFd,
        trusted_uid: u32,
        mappings: Arc<Table>,
    ) -> io::Result<impl Future<Output = io::Result<Self>>> {
        let credentials = rustix::net::sockopt::socket_peercred(&fd)?;
        if credentials.uid.as_raw() != trusted_uid {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        let socket = ShutdownSocket(rustix::io::fcntl_dupfd_cloexec(&fd, 0)?);
        let wake = Arc::new(PressureWake::default());
        let monitor = PressureMonitor::new(Arc::clone(&wake))?;
        log::debug!("control handshake: resources={}", mappings.resource_count());
        let builder = zbus::connection::Builder::async_io_unix_stream(
            std::os::unix::net::UnixStream::from(fd),
        )
        .server(zbus::Guid::generate())
        .map_err(io::Error::other)?
        .p2p()
        .auth_mechanism(zbus::AuthMechanism::External)
        .max_queued(32)
        .serve_at(
            "/com/github/rosetta/Executor",
            interface::ExecutorControl::new(mappings, wake),
        )
        .map_err(io::Error::other)?;
        Ok(async move {
            let connection = futures_lite::future::race(
                async { builder.build().await.map_err(io::Error::other) },
                async {
                    async_io::Timer::after(Duration::from_secs(5)).await;
                    Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
                },
            )
            .await?;
            Ok(Self {
                socket,
                connection,
                monitor,
            })
        })
    }

    /// 消费服务所有权并立即首报，直到断连或监测失败。
    /// 调用方须把意外结束转为执行器停止请求；本服务不管理执行线程或 join。
    pub async fn run(self) -> io::Result<()> {
        let Self {
            socket,
            connection,
            monitor,
        } = self;
        let result = futures_lite::future::race(
            async {
                connection.closed().await;
                Ok(())
            },
            monitor.run(&connection),
        )
        .await;
        // 先打断潜在阻塞写，再等 zbus 的关闭；future 被取消时 guard 同样执行。
        drop(socket);
        let _ = connection.close().await;
        result
    }
}

#[cfg(test)]
mod tests;
