//! 执行端 FD 压力采样与主动报告；运行在独立同步线程，不参与映射预算或执行器停止编排。
#![forbid(unsafe_code)]

use std::{
    io,
    mem::MaybeUninit,
    os::fd::OwnedFd,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use policy::Band;
pub use policy::Snapshot;

mod policy;
mod sampling;
mod wake;

/// 压力快照接收端；Android 生产路径经 `IExecutorObserver` NDK Binder 发送，测试使用内存实现。
pub trait PressureSink: Send + Sync {
    fn on_snapshot(&self, snapshot: Snapshot, reserve: u32) -> io::Result<()>;
}

/// 合并压力事件并支持立即停止等待，不持有连接或资源表。
#[derive(Default)]
pub struct PressureWake {
    state: Mutex<WakeState>,
    condvar: Condvar,
}

#[derive(Default)]
struct WakeState {
    dirty: bool,
    stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitOutcome {
    Event,
    Timeout,
    Stopped,
}

impl PressureWake {
    pub fn changed(&self) {
        {
            let mut state = self.state.lock().expect("压力事件锁损坏");
            if state.stopped {
                return;
            }
            state.dirty = true;
        }
        self.condvar.notify_one();
    }

    pub fn stop(&self) {
        {
            let mut state = self.state.lock().expect("压力事件锁损坏");
            state.stopped = true;
        }
        self.condvar.notify_all();
    }
}

pub struct PressureMonitor {
    directory: OwnedFd,
    buffer: [MaybeUninit<u8>; 8192],
    wake: Arc<PressureWake>,
    published: Option<Snapshot>,
    band: Band,
    interval: Duration,
}

impl PressureMonitor {
    pub const RESERVE: u32 = 64;
    const MERGE: Duration = Duration::from_millis(50);
    const ACTIVE: Duration = Duration::from_millis(250);
    const MAX_IDLE: Duration = Duration::from_secs(30);

    pub fn new(wake: Arc<PressureWake>) -> io::Result<Self> {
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

    /// 同步采样初始快照并记录为已发布基线，供 `ExecutorReady` 直接带回 Sentry。
    pub fn initial_snapshot(&mut self) -> io::Result<Snapshot> {
        let snapshot = self.sample()?;
        self.band = Self::classify(Band::Normal, snapshot);
        self.published = Some(snapshot);
        Ok(snapshot)
    }

    /// 持续监测 FD 压力直至停止或接收端报错。
    /// 若调用前已通过 `initial_snapshot` 采集初值，则直接进入事件/定时等待。
    pub fn run(mut self, sink: &dyn PressureSink) -> io::Result<()> {
        let mut previous_sample = self.published;
        let mut earliest = Instant::now();
        loop {
            let event = if self.published.is_some() {
                match self.wake.wait_for(self.interval) {
                    WaitOutcome::Stopped => return Ok(()),
                    WaitOutcome::Event => true,
                    WaitOutcome::Timeout => false,
                }
            } else {
                false
            };
            if self.published.is_some() {
                let due = if event {
                    earliest.max(Instant::now() + Self::MERGE)
                } else {
                    earliest
                };
                if !self.wake.sleep_until(due) {
                    return Ok(());
                }
            }
            // 合并等待窗口内的事件；扫描及报告期间的新事件仍留给下一轮。
            self.wake.clear_dirty();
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
            // 不让持续事件或大目录使采样占满监测线程。
            earliest = Instant::now() + Self::MERGE.max(elapsed * 32);
            if notify {
                sink.on_snapshot(snapshot, Self::RESERVE)?;
                self.published = Some(snapshot);
                self.band = band;
            }
        }
    }
}

#[cfg(test)]
mod tests;
