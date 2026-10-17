//! 执行端的 ExecutorControl D-Bus 服务:与 sentry 的点对点连接、握手与
//! FilesUpdated 映射 FD 交付和反向资源压力通知。
#![forbid(unsafe_code)]

use super::sys::{fatal, shutdown};
use core::sync::atomic::Ordering;
use std::{
    io,
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// 由可信初始化交付的 native D-Bus 端点，接管映射 FD。
pub struct ControlServer {
    connection: zbus::Connection,
    sampler: Mutex<Option<super::sys::DescriptorSampler>>,
    pressure: Arc<PressureWake>,
}

/// 握手与 Binder attach 并行,创建 guest 线程前才等待完成。
struct ControlHandshake {
    result: std::sync::Mutex<Option<Result<zbus::Connection, String>>>,
    changed: std::sync::Condvar,
}

pub struct ControlRuntime {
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
        let join = std::thread::Builder::new()
            .name("a64-control".into())
            .spawn(move || {
                futures_lite::future::block_on(async {
                    let server = ControlServer::start(fd, trusted_uid, mappings).await;
                    *ready.result.lock().expect("控制握手锁损坏") = Some(
                        server
                            .as_ref()
                            .map(|server| server.connection().clone())
                            .map_err(|error| error.to_string()),
                    );
                    ready.changed.notify_all();
                    if let Ok(server) = server {
                        let result = server.closed().await;
                        if !stop.load(Ordering::Acquire) {
                            fatal(format!("执行端控制连接已关闭: {result:?}"));
                        }
                    }
                });
            })?;
        Ok(Self {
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
    ) -> io::Result<Self> {
        let sampler = super::sys::DescriptorSampler::new()?;
        let pressure = Arc::new(PressureWake::default());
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
                ExecutorControl {
                    mappings,
                    pressure: Arc::clone(&pressure),
                },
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
        Ok(Self {
            connection,
            sampler: Mutex::new(Some(sampler)),
            pressure,
        })
    }

    pub async fn closed(&self) -> io::Result<()> {
        let sampler = self
            .sampler
            .lock()
            .expect("资源采样器锁损坏")
            .take()
            .ok_or_else(|| io::Error::other("重复运行资源监测"))?;
        let mut monitor = PressureMonitor::new(sampler, Arc::clone(&self.pressure));
        let result = futures_lite::future::race(
            async {
                self.connection.closed().await;
                Ok(())
            },
            monitor.run(&self.connection),
        )
        .await;
        if result.is_err() {
            let _ = self.connection.clone().close().await;
        }
        result
    }

    pub async fn close(self) -> io::Result<()> {
        self.connection.close().await.map_err(io::Error::other)
    }
}

struct ExecutorControl {
    mappings: std::sync::Arc<super::files::Table>,
    pressure: Arc<PressureWake>,
}

#[zbus::interface(name = "com.github.rosetta.ExecutorControl")]
impl ExecutorControl {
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
        let changed = !descriptors.is_empty() || !retired.is_empty();
        let applied = self.mappings.updated(super::files::Update {
            base_revision,
            revision,
            descriptors,
            upsert,
            removed,
            retired,
            files: files.into_iter().map(OwnedFd::from).collect(),
        })?;
        // Mapping ownership is committed and its mutex released before waking
        // the independent monitor. Never wait for Sentry inside this handler.
        if changed {
            self.pressure.changed();
        }
        Ok(applied)
    }
}

#[derive(Default)]
struct PressureWake {
    state: Mutex<PressureWakeState>,
}

#[derive(Default)]
struct PressureWakeState {
    dirty: bool,
    waker: Option<std::task::Waker>,
}

impl PressureWake {
    fn changed(&self) {
        let wake = {
            let mut state = self.state.lock().expect("资源事件锁损坏");
            state.dirty = true;
            state.waker.take()
        };
        if let Some(waker) = wake {
            waker.wake();
        }
    }

    fn clear(&self) {
        let previous = {
            let mut state = self.state.lock().expect("资源事件锁损坏");
            state.dirty = false;
            state.waker.take()
        };
        drop(previous);
    }

    async fn wait(&self) {
        futures_lite::future::poll_fn(|context| {
            let mut state = self.state.lock().expect("资源事件锁损坏");
            if state.dirty {
                state.dirty = false;
                std::task::Poll::Ready(())
            } else {
                let previous = state.waker.replace(context.waker().clone());
                drop(state);
                drop(previous);
                std::task::Poll::Pending
            }
        })
        .await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressureBand {
    Normal,
    Tight,
    Critical,
}

struct PressureMonitor {
    sampler: super::sys::DescriptorSampler,
    wake: Arc<PressureWake>,
    published: Option<FdPressure>,
    band: PressureBand,
    interval: Duration,
}

#[derive(Clone, Copy)]
struct FdPressure {
    soft_limit: u32,
    open_count: u32,
}

impl PressureMonitor {
    const RESERVE: u32 = 64;
    const MERGE: Duration = Duration::from_millis(50);
    const ACTIVE: Duration = Duration::from_millis(250);
    const MAX_IDLE: Duration = Duration::from_secs(30);

    fn new(sampler: super::sys::DescriptorSampler, wake: Arc<PressureWake>) -> Self {
        Self {
            sampler,
            wake,
            published: None,
            band: PressureBand::Normal,
            interval: Self::ACTIVE,
        }
    }

    fn classify(previous: PressureBand, limit: u32, free: u32) -> PressureBand {
        if free <= Self::RESERVE || (previous == PressureBand::Critical && free < Self::RESERVE * 2)
        {
            PressureBand::Critical
        } else if free <= (limit / 8).max(Self::RESERVE * 2)
            || (previous != PressureBand::Normal && free < (limit / 4).max(Self::RESERVE * 4))
        {
            PressureBand::Tight
        } else {
            PressureBand::Normal
        }
    }

    fn significant(
        previous: &FdPressure,
        current: &FdPressure,
        old_band: PressureBand,
        band: PressureBand,
    ) -> bool {
        let old_free = previous.soft_limit.saturating_sub(previous.open_count);
        let free = current.soft_limit.saturating_sub(current.open_count);
        previous.soft_limit != current.soft_limit
            || band != old_band
            || (band == PressureBand::Critical && free < old_free)
            || free.abs_diff(old_free) >= (old_free / 8).max(Self::RESERVE / 4)
    }

    fn next_interval(band: PressureBand, activity: bool, previous: Duration) -> Duration {
        match band {
            PressureBand::Critical => Self::MERGE,
            PressureBand::Tight => Self::ACTIVE,
            PressureBand::Normal if activity => Self::ACTIVE,
            PressureBand::Normal => (previous * 2).min(Self::MAX_IDLE),
        }
    }

    async fn publish(
        &self,
        connection: &zbus::Connection,
        snapshot: &FdPressure,
    ) -> io::Result<()> {
        futures_lite::future::race(
            async {
                let reply = connection
                    .call_method(
                        None::<&str>,
                        "/com/github/rosetta/Sentry",
                        Some("com.github.rosetta.SentryControl"),
                        "ResourcePressureChanged",
                        &(snapshot.soft_limit, snapshot.open_count, Self::RESERVE),
                    )
                    .await
                    .map_err(io::Error::other)?;
                reply.body().deserialize::<()>().map_err(io::Error::other)
            },
            async {
                async_io::Timer::after(Duration::from_secs(5)).await;
                Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
            },
        )
        .await
    }

    async fn run(&mut self, connection: &zbus::Connection) -> io::Result<()> {
        let mut previous_sample = None;
        let mut earliest = Instant::now();
        loop {
            let event = if self.published.is_some() {
                futures_lite::future::race(
                    async {
                        self.wake.wait().await;
                        true
                    },
                    async {
                        async_io::Timer::after(self.interval).await;
                        false
                    },
                )
                .await
            } else {
                false
            };
            if self.published.is_some() {
                let due = if event {
                    earliest.max(Instant::now() + Self::MERGE)
                } else {
                    earliest
                };
                async_io::Timer::at(due).await;
            }
            // Coalesce the bounded event window. Events during the subsequent
            // scan remain dirty and trigger another pass; no wake can be lost.
            self.wake.clear();
            let started = Instant::now();
            let (limit, count) = self.sampler.sample()?;
            let elapsed = started.elapsed();
            let snapshot = FdPressure {
                soft_limit: limit,
                open_count: count,
            };
            let band = Self::classify(self.band, limit, limit.saturating_sub(count));
            let notify = self
                .published
                .as_ref()
                .is_none_or(|last| Self::significant(last, &snapshot, self.band, band));
            let activity = event || previous_sample != Some((limit, count));
            self.interval = Self::next_interval(band, activity, self.interval);
            previous_sample = Some((limit, count));
            // Bound census CPU even with many descriptors and continual events.
            earliest = Instant::now() + Self::MERGE.max(elapsed * 32);
            if notify {
                self.publish(connection, &snapshot).await?;
                self.published = Some(snapshot);
                self.band = band;
            }
        }
    }
}

impl Drop for PressureMonitor {
    fn drop(&mut self) {
        self.wake.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_hysteresis_significance_and_idle_backoff() {
        assert_eq!(
            PressureMonitor::classify(PressureBand::Normal, 1024, 64),
            PressureBand::Critical
        );
        assert_eq!(
            PressureMonitor::classify(PressureBand::Critical, 1024, 100),
            PressureBand::Critical
        );
        assert_eq!(
            PressureMonitor::classify(PressureBand::Critical, 1024, 128),
            PressureBand::Tight
        );
        assert_eq!(
            PressureMonitor::classify(PressureBand::Tight, 1024, 255),
            PressureBand::Tight
        );
        assert_eq!(
            PressureMonitor::classify(PressureBand::Tight, 1024, 256),
            PressureBand::Normal
        );
        let previous = FdPressure {
            soft_limit: 1024,
            open_count: 100,
        };
        let mut current = previous;
        current.open_count += 1;
        assert!(!PressureMonitor::significant(
            &previous,
            &current,
            PressureBand::Normal,
            PressureBand::Normal
        ));
        current.open_count += 128;
        assert!(PressureMonitor::significant(
            &previous,
            &current,
            PressureBand::Normal,
            PressureBand::Normal
        ));
        let mut interval = PressureMonitor::ACTIVE;
        for _ in 0..32 {
            interval = PressureMonitor::next_interval(PressureBand::Normal, false, interval);
        }
        assert_eq!(interval, PressureMonitor::MAX_IDLE);
        assert_eq!(
            PressureMonitor::next_interval(PressureBand::Normal, true, interval),
            PressureMonitor::ACTIVE
        );
        assert_eq!(
            PressureMonitor::next_interval(PressureBand::Critical, false, interval),
            PressureMonitor::MERGE
        );
        assert_eq!(
            PressureMonitor::classify(PressureBand::Normal, 0, 0),
            PressureBand::Critical
        );
    }

    #[test]
    fn resource_events_coalesce_without_losing_future_wakes() {
        let events = PressureWake::default();
        for _ in 0..1000 {
            events.changed();
        }
        futures_lite::future::block_on(events.wait());
        assert!(!events.state.lock().unwrap().dirty);
        events.changed();
        futures_lite::future::block_on(events.wait());
        assert!(!events.state.lock().unwrap().dirty);
    }
}
