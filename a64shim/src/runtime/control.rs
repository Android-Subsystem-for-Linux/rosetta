//! 执行端的 ExecutorControl D-Bus 服务:与 sentry 的点对点连接、握手与
//! 三个方法(CachesUpdated、FilesUpdated、Tgkill)。原生调用经 sys 完成。
#![forbid(unsafe_code)]

use super::sys::{fatal, pid, shutdown, syscall};
use core::sync::atomic::Ordering;
use std::{io, os::fd::OwnedFd};

/// 由可信初始化交付的 native D-Bus 端点。代发原始 tgkill 并接管映射 FD。
pub struct ControlServer {
    connection: zbus::Connection,
}

/// 握手与 Binder attach 并行,创建 guest 线程前才等待完成。
struct ControlHandshake {
    result: std::sync::Mutex<Option<Result<zbus::Connection, String>>>,
    changed: std::sync::Condvar,
}

pub struct ControlRuntime {
    ledger: std::sync::Arc<super::cache::Ledger>,
    socket: OwnedFd,
    state: std::sync::Arc<ControlHandshake>,
    stopping: std::sync::Arc<core::sync::atomic::AtomicBool>,
    join: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl ControlRuntime {
    pub fn start(
        fd: OwnedFd,
        trusted_uid: u32,
        mappings: std::sync::Arc<super::files::Table>,
    ) -> io::Result<Self> {
        let socket = rustix::io::fcntl_dupfd_cloexec(&fd, 0)?;
        let state = std::sync::Arc::new(ControlHandshake {
            result: std::sync::Mutex::new(None),
            changed: std::sync::Condvar::new(),
        });
        let stopping = std::sync::Arc::new(core::sync::atomic::AtomicBool::new(false));
        let ready = std::sync::Arc::clone(&state);
        let stop = std::sync::Arc::clone(&stopping);
        let ledger = std::sync::Arc::new(super::cache::Ledger::default());
        let directory = std::sync::Arc::clone(&ledger);
        let join = std::thread::Builder::new()
            .name("a64-control".into())
            .spawn(move || {
                futures_lite::future::block_on(async {
                    let server = ControlServer::start(fd, trusted_uid, mappings, directory).await;
                    *ready.result.lock().expect("控制握手锁损坏") = Some(
                        server
                            .as_ref()
                            .map(|server| server.connection().clone())
                            .map_err(|error| error.to_string()),
                    );
                    ready.changed.notify_all();
                    if let Ok(server) = server {
                        server.closed().await;
                        if !stop.load(Ordering::Acquire) {
                            fatal("执行端控制连接已关闭");
                        }
                    }
                });
            })?;
        Ok(Self {
            ledger,
            socket,
            state,
            stopping,
            join: std::sync::Mutex::new(Some(join)),
        })
    }

    pub fn ready(&self) -> io::Result<()> {
        let state = self.state.result.lock().expect("控制握手锁损坏");
        let (state, _) = self
            .state
            .changed
            .wait_timeout_while(state, std::time::Duration::from_secs(6), |state| {
                state.is_none()
            })
            .expect("控制握手等待损坏");
        match state.as_ref() {
            Some(Ok(_)) => Ok(()),
            Some(Err(error)) => Err(io::Error::other(error.clone())),
            None => Err(io::Error::from_raw_os_error(libc::ETIMEDOUT)),
        }
    }

    pub fn connection(&self) -> Option<Result<zbus::Connection, String>> {
        self.state.result.lock().expect("控制握手锁损坏").clone()
    }
    pub fn ledger(&self) -> std::sync::Arc<super::cache::Ledger> {
        std::sync::Arc::clone(&self.ledger)
    }

    pub fn stop(&self) {
        // 串行 join,所有 stop 调用者都等待同一次线程回收。
        let mut join = self.join.lock().expect("控制线程表损坏");
        self.stopping.store(true, Ordering::Release);
        shutdown(&self.socket);
        if let Some(thread) = join.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ControlRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

impl ControlServer {
    pub fn connection(&self) -> &zbus::Connection {
        &self.connection
    }
    pub async fn start(
        fd: OwnedFd,
        trusted_uid: u32,
        mappings: std::sync::Arc<super::files::Table>,
        ledger: std::sync::Arc<super::cache::Ledger>,
    ) -> io::Result<Self> {
        let credentials = rustix::net::sockopt::socket_peercred(&fd)?;
        if credentials.uid.as_raw() != trusted_uid {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        let stream = std::os::unix::net::UnixStream::from(fd);
        let builder = zbus::connection::Builder::async_io_unix_stream(stream)
            .server(zbus::Guid::generate())
            .map_err(io::Error::other)?
            .p2p()
            .auth_mechanism(zbus::AuthMechanism::External)
            .max_queued(32)
            .serve_at(
                "/com/github/rosetta/Executor",
                ExecutorControl { mappings, ledger },
            )
            .map_err(io::Error::other)?;
        let connection = futures_lite::future::race(
            async { builder.build().await.map_err(io::Error::other) },
            async {
                async_io::Timer::after(std::time::Duration::from_secs(5)).await;
                Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
            },
        )
        .await?;
        Ok(Self { connection })
    }

    pub async fn closed(&self) {
        self.connection.closed().await;
    }

    pub async fn close(self) -> io::Result<()> {
        self.connection.close().await.map_err(io::Error::other)
    }
    #[cfg(feature = "probe")]
    pub fn ledger_on(
        connection: &zbus::Connection,
    ) -> io::Result<std::sync::Arc<super::cache::Ledger>> {
        futures_lite::future::block_on(async {
            let interface = connection
                .object_server()
                .interface::<_, ExecutorControl>("/com/github/rosetta/Executor")
                .await
                .map_err(io::Error::other)?;
            Ok(std::sync::Arc::clone(&interface.get().await.ledger))
        })
    }
}

struct ExecutorControl {
    mappings: std::sync::Arc<super::files::Table>,
    ledger: std::sync::Arc<super::cache::Ledger>,
}

#[zbus::interface(name = "com.github.rosetta.ExecutorControl")]
impl ExecutorControl {
    fn caches_updated(
        &self,
        base_revision: u64,
        revision: u64,
        available: bool,
        upsert: Vec<(String, String, u64)>,
        removed: Vec<(String, String)>,
    ) -> Result<u64, super::cache::LedgerError> {
        self.ledger
            .updated(base_revision, revision, available, upsert, removed)
    }
    #[allow(clippy::too_many_arguments)] // Seven fields are the approved D-Bus wire arguments.
    fn files_updated(
        &self,
        base_revision: u64,
        revision: u64,
        descriptors: Vec<(u64, u32)>,
        upsert: Vec<(u64, u64)>,
        removed: Vec<u64>,
        retired: Vec<u64>,
        files: Vec<zbus::zvariant::OwnedFd>,
    ) -> Result<u64, super::files::UpdateError> {
        self.mappings.updated(super::files::Update {
            base_revision,
            revision,
            descriptors,
            upsert,
            removed,
            retired,
            files: files.into_iter().map(OwnedFd::from).collect(),
        })
    }

    fn tgkill(&self, tgid: i32, tid: i32, signo: i32) -> i32 {
        if tgid != pid() {
            return libc::EINVAL;
        }
        let result = syscall(
            libc::SYS_tgkill as u64,
            [
                tgid as i64 as u64,
                tid as i64 as u64,
                signo as i64 as u64,
                0,
                0,
                0,
            ],
        );
        if result < 0 { -result as i32 } else { 0 }
    }
}
