//! Coroutine-native command bridge between Rust's `VideoServer` and Kotlin's `VideoDecoderHost`.
//!
//! Commands flow strictly FIFO over a `tokio::sync::mpsc::UnboundedChannel`; synchronous
//! lifecycle operations (`Create`, `Flush`, `Destroy`) await a per-request `tokio::sync::oneshot`
//! reply completed by Kotlin via `NativeDisplaySession::video_complete_command`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

use super::protocol::NativeVideoCodec;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(target_os = "android", feature = "android-display"),
    derive(uniffi::Enum)
)]
pub enum NativeVideoCommand {
    Create {
        request_id: u64,
        decoder_id: u64,
        codec: NativeVideoCodec,
        width: i32,
        height: i32,
        surface_window: u64,
    },
    FeedInput {
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
    },
    ReleaseOutput {
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
        render: bool,
    },
    Flush {
        request_id: u64,
        decoder_id: u64,
        generation: u64,
    },
    Destroy {
        request_id: u64,
        decoder_id: u64,
    },
}

type PendingMap = HashMap<u64, oneshot::Sender<Result<(), String>>>;

pub struct VideoCommandBridge {
    tx: Mutex<Option<mpsc::UnboundedSender<NativeVideoCommand>>>,
    rx: AsyncMutex<mpsc::UnboundedReceiver<NativeVideoCommand>>,
    next_request_id: AtomicU64,
    pending: Arc<Mutex<PendingMap>>,
}

struct PendingGuard {
    pending: Arc<Mutex<PendingMap>>,
    request_id: u64,
    armed: bool,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.request_id);
        }
    }
}

impl Default for VideoCommandBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoCommandBridge {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx: Mutex::new(Some(tx)),
            rx: AsyncMutex::new(rx),
            next_request_id: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn send(&self, cmd: NativeVideoCommand) {
        let guard = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(cmd);
        }
    }

    pub async fn request(
        &self,
        make_cmd: impl FnOnce(u64) -> NativeVideoCommand,
    ) -> Result<(), String> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let tx_guard = self
                .tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(tx) = tx_guard.as_ref() else {
                return Err("video command bridge closed".into());
            };
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(request_id, reply_tx);
            if tx.send(make_cmd(request_id)).is_err() {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&request_id);
                return Err("video command receiver dropped".into());
            }
        }
        let mut cleanup = PendingGuard {
            pending: Arc::clone(&self.pending),
            request_id,
            armed: true,
        };
        let result = reply_rx.await;
        cleanup.armed = false;
        result.unwrap_or_else(|_| Err("video host closed before completing command".into()))
    }

    pub fn complete(&self, request_id: u64, error: Option<String>) {
        let waiter = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id);
        if let Some(tx) = waiter {
            let _ = tx.send(match error {
                None => Ok(()),
                Some(msg) => Err(msg),
            });
        }
    }

    pub async fn next(&self) -> Option<NativeVideoCommand> {
        self.rx.lock().await.recv().await
    }

    pub fn close(&self) {
        self.tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn request_completes_ok_and_error() {
        let bridge = Arc::new(VideoCommandBridge::new());
        let b_req = Arc::clone(&bridge);
        let ok_task = tokio::spawn(async move {
            b_req
                .request(|request_id| NativeVideoCommand::Create {
                    request_id,
                    decoder_id: 7,
                    codec: NativeVideoCodec::H264,
                    width: 1920,
                    height: 1080,
                    surface_window: 0x1234,
                })
                .await
        });

        let cmd = bridge.next().await.expect("Create command");
        let NativeVideoCommand::Create {
            request_id,
            decoder_id,
            ..
        } = cmd
        else {
            panic!("unexpected command: {cmd:?}");
        };
        assert_eq!(decoder_id, 7);
        bridge.complete(request_id, None);
        assert_eq!(ok_task.await.unwrap(), Ok(()));

        let b_err = Arc::clone(&bridge);
        let err_task = tokio::spawn(async move {
            b_err
                .request(|request_id| NativeVideoCommand::Flush {
                    request_id,
                    decoder_id: 7,
                    generation: 2,
                })
                .await
        });
        let NativeVideoCommand::Flush { request_id, .. } = bridge.next().await.unwrap() else {
            panic!("expected Flush");
        };
        bridge.complete(request_id, Some("codec died".into()));
        assert_eq!(err_task.await.unwrap(), Err("codec died".into()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn close_wakes_pending_requests_and_ends_stream() {
        let bridge = Arc::new(VideoCommandBridge::new());
        bridge.send(NativeVideoCommand::FeedInput {
            decoder_id: 1,
            generation: 1,
            mc_index: 3,
        });
        let b_req = Arc::clone(&bridge);
        let waiter = tokio::spawn(async move {
            b_req
                .request(|request_id| NativeVideoCommand::Destroy {
                    request_id,
                    decoder_id: 1,
                })
                .await
        });
        tokio::task::yield_now().await;
        bridge.close();

        assert!(waiter.await.unwrap().is_err());
        assert!(matches!(
            bridge.next().await,
            Some(NativeVideoCommand::FeedInput { mc_index: 3, .. })
        ));
        assert!(matches!(
            bridge.next().await,
            Some(NativeVideoCommand::Destroy { decoder_id: 1, .. })
        ));
        assert_eq!(bridge.next().await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dropping_request_future_cleans_up_pending_entry() {
        let bridge = VideoCommandBridge::new();
        {
            let fut = bridge.request(|request_id| NativeVideoCommand::Flush {
                request_id,
                decoder_id: 9,
                generation: 4,
            });
            let mut fut = std::pin::pin!(fut);
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(fut.as_mut().poll(&mut cx).is_pending());
            assert_eq!(bridge.pending.lock().unwrap().len(), 1);
        }
        assert!(bridge.pending.lock().unwrap().is_empty());
    }
}
