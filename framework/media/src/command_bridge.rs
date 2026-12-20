//! Generic FIFO coroutine-native command/reply bridge between Rust IPC servers and Kotlin host
//! actors (`VideoDecoderHost`, `CameraSessionHost`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use asl_foundation::sync::MutexUnpoisonExt;

type PendingMap<Reply> = HashMap<u64, oneshot::Sender<Reply>>;

struct PendingGuard<Reply> {
    pending: Arc<Mutex<PendingMap<Reply>>>,
    request_id: u64,
    armed: bool,
}

impl<Reply> Drop for PendingGuard<Reply> {
    fn drop(&mut self) {
        if self.armed {
            self.pending.lock_unpoison().remove(&self.request_id);
        }
    }
}

/// FIFO async request/reply command channel driving a single host consumer loop.
///
/// Supports both fire-and-forget commands ([`Self::send`]) and correlated request/reply calls
/// ([`Self::request`] paired with [`Self::complete`]), automatically removing pending entries if
/// a caller future is cancelled before completion.
pub struct CommandBridge<Cmd, Reply> {
    tx: Mutex<Option<mpsc::UnboundedSender<Cmd>>>,
    rx: AsyncMutex<mpsc::UnboundedReceiver<Cmd>>,
    next_request_id: AtomicU64,
    pending: Arc<Mutex<PendingMap<Reply>>>,
}

impl<Cmd, Reply> Default for CommandBridge<Cmd, Reply> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Cmd, Reply> CommandBridge<Cmd, Reply> {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx: Mutex::new(Some(tx)),
            rx: AsyncMutex::new(rx),
            next_request_id: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Enqueues a fire-and-forget command; silently ignored once closed.
    pub fn send(&self, cmd: Cmd) {
        if let Some(tx) = self.tx.lock_unpoison().as_ref() {
            let _ = tx.send(cmd);
        }
    }

    /// Enqueues a correlated command and suspends until [`Self::complete`] delivers its reply.
    /// Returns `None` if the bridge is closed or the receiver is dropped before completion.
    pub async fn request(&self, make_cmd: impl FnOnce(u64) -> Cmd) -> Option<Reply> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let tx_guard = self.tx.lock_unpoison();
            let tx = tx_guard.as_ref()?;
            self.pending.lock_unpoison().insert(request_id, reply_tx);
            if tx.send(make_cmd(request_id)).is_err() {
                self.pending.lock_unpoison().remove(&request_id);
                return None;
            }
        }
        let mut guard = PendingGuard {
            pending: Arc::clone(&self.pending),
            request_id,
            armed: true,
        };
        let reply = reply_rx.await.ok();
        guard.armed = false;
        reply
    }

    /// Completes the waiter associated with `request_id`.
    pub fn complete(&self, request_id: u64, reply: Reply) {
        if let Some(tx) = self.pending.lock_unpoison().remove(&request_id) {
            let _ = tx.send(reply);
        }
    }

    /// Suspends until the next queued command arrives, returning `None` after [`Self::close`].
    pub async fn next(&self) -> Option<Cmd> {
        self.rx.lock().await.recv().await
    }

    /// Closes the command channel and wakes all pending request waiters with `None`.
    pub fn close(&self) {
        self.tx.lock_unpoison().take();
        self.pending.lock_unpoison().clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::CommandBridge;

    #[tokio::test(flavor = "current_thread")]
    async fn request_completes_and_close_wakes_waiters() {
        let bridge = Arc::new(CommandBridge::<(u64, &'static str), i32>::new());
        let b = Arc::clone(&bridge);
        let req = tokio::spawn(async move { b.request(|id| (id, "start")).await });

        let (id, label) = bridge.next().await.expect("command");
        assert_eq!(label, "start");
        bridge.complete(id, 42);
        assert_eq!(req.await.expect("join"), Some(42));

        bridge.send((0, "notify"));
        let b2 = Arc::clone(&bridge);
        let waiter = tokio::spawn(async move { b2.request(|id| (id, "stop")).await });
        tokio::task::yield_now().await;
        bridge.close();

        assert_eq!(waiter.await.expect("join waiter"), None);
        assert_eq!(bridge.next().await, Some((0, "notify")));
        assert!(matches!(bridge.next().await, Some((_, "stop"))));
        assert_eq!(bridge.next().await, None);
    }
}
