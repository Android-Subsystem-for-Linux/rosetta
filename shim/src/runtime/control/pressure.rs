//! 控制连接内的 FD 压力采样与主动报告，不参与映射预算或执行器停止编排。
#![forbid(unsafe_code)]

use std::{
    io,
    mem::MaybeUninit,
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
    task::Waker,
    time::{Duration, Instant},
};

use policy::{Band, Snapshot};

mod policy;
mod sampling;
mod wake;

/// 只合并采样事件，不累计请求，也不持有连接或资源表。
#[derive(Default)]
pub(super) struct PressureWake {
    state: Mutex<WakeState>,
}

#[derive(Default)]
struct WakeState {
    dirty: bool,
    waker: Option<Waker>,
}

impl PressureWake {
    pub(super) fn changed(&self) {
        let wake = {
            let mut state = self.state.lock().expect("压力事件锁损坏");
            state.dirty = true;
            state.waker.take()
        };
        // 唤醒可能立即执行调度器代码，必须先释放事件锁。
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

pub(super) struct PressureMonitor {
    directory: OwnedFd,
    buffer: [MaybeUninit<u8>; 8192],
    wake: Arc<PressureWake>,
    published: Option<Snapshot>,
    band: Band,
    interval: Duration,
}

impl PressureMonitor {
    const RESERVE: u32 = 64;
    const MERGE: Duration = Duration::from_millis(50);
    const ACTIVE: Duration = Duration::from_millis(250);
    const MAX_IDLE: Duration = Duration::from_secs(30);

    pub(super) fn new(wake: Arc<PressureWake>) -> io::Result<Self> {
        // 在可能发生 EMFILE 前取得目录引用；之后的采样不再打开 FD。
        let directory = rustix::fs::openat(
            rustix::fs::CWD,
            c"/proc/self/fd",
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        Ok(Self {
            directory,
            buffer: [MaybeUninit::uninit(); 8192],
            wake,
            published: None,
            band: Band::Normal,
            interval: Self::ACTIVE,
        })
    }

    async fn publish(&self, connection: &zbus::Connection, snapshot: Snapshot) -> io::Result<()> {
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

    /// 首次不等待事件或定时器；以后同一时间最多一个反向报告在途。
    /// 连接关闭由所属控制任务同时观察，丢弃本 future 即取消采样和等待。
    pub(super) async fn run(mut self, connection: &zbus::Connection) -> io::Result<()> {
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
            // 合并等待窗口内的事件；扫描及报告期间的新事件仍留给下一轮。
            self.wake.clear();
            let started = Instant::now();
            let snapshot = self.sample()?;
            let elapsed = started.elapsed();
            let band = Self::classify(self.band, snapshot);
            let notify = self
                .published
                .is_none_or(|last| Self::significant(last, snapshot, self.band, band));
            let activity = event || previous_sample != Some(snapshot);
            self.interval = Self::next_interval(band, activity, self.interval);
            previous_sample = Some(snapshot);
            // 不让持续事件或大目录使采样占满控制线程。
            earliest = Instant::now() + Self::MERGE.max(elapsed * 32);
            if notify {
                self.publish(connection, snapshot).await?;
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
mod tests;
