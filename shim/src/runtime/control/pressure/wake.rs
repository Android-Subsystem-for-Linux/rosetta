//! 同一事件状态的等待与清理；调度器 Waker 的操作全部在锁外完成。

use super::PressureWake;

impl PressureWake {
    pub(super) fn clear(&self) {
        let previous = {
            let mut state = self.state.lock().expect("压力事件锁损坏");
            state.dirty = false;
            state.waker.take()
        };
        drop(previous);
    }

    pub(super) async fn wait(&self) {
        futures_lite::future::poll_fn(|context| {
            let replacement = context.waker().clone();
            let mut state = self.state.lock().expect("压力事件锁损坏");
            if state.dirty {
                state.dirty = false;
                drop(state);
                drop(replacement);
                std::task::Poll::Ready(())
            } else {
                let previous = state.waker.replace(replacement);
                drop(state);
                drop(previous);
                std::task::Poll::Pending
            }
        })
        .await;
    }
}
