//! 压力事件条件变量等待与可中断定时睡眠。

use super::{Duration, Instant, PressureWake, WaitOutcome};

impl PressureWake {
    pub(super) fn clear_dirty(&self) {
        let mut state = self.state.lock().expect("压力事件锁损坏");
        state.dirty = false;
    }

    pub(super) fn wait_for(&self, timeout: Duration) -> WaitOutcome {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().expect("压力事件锁损坏");
        loop {
            if state.stopped {
                return WaitOutcome::Stopped;
            }
            if state.dirty {
                state.dirty = false;
                return WaitOutcome::Event;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return WaitOutcome::Timeout;
            };
            let (next, wait) = self
                .condvar
                .wait_timeout(state, remaining)
                .expect("压力事件锁损坏");
            state = next;
            if wait.timed_out() && !state.stopped && !state.dirty {
                return WaitOutcome::Timeout;
            }
        }
    }

    /// 睡眠至 `deadline`；若期间收到停止信号立即返回 `false`。
    pub(super) fn sleep_until(&self, deadline: Instant) -> bool {
        let mut state = self.state.lock().expect("压力事件锁损坏");
        loop {
            if state.stopped {
                return false;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return true;
            };
            let (next, _) = self
                .condvar
                .wait_timeout(state, remaining)
                .expect("压力事件锁损坏");
            state = next;
        }
    }
}
