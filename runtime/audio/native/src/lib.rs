#[cfg(all(feature = "pulse-server", any(test, target_os = "android")))]
mod activity;
#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod endpoint;
#[cfg(target_os = "android")]
mod output;
#[cfg(any(test, target_os = "android"))]
mod policy;
#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod pulse;
#[cfg(any(test, target_os = "android"))]
mod ring;
#[cfg(target_os = "android")]
mod wake;

#[cfg(all(target_os = "android", feature = "pulse-server"))]
uniffi::setup_scaffolding!();

#[cfg(all(target_os = "android", feature = "pulse-server"))]
pub use activity::{FocusMode, PlaybackActivity};
#[cfg(all(target_os = "android", feature = "pulse-server"))]
pub use api::{AudioError, AudioServer};

#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod api {
    use crate::{
        activity::{self, ActivityReceiver, FocusMode, FocusState, PlaybackActivity},
        endpoint::Endpoint,
        pulse::Server,
        wake::WakeEvent,
    };
    use std::{ffi::CString, fmt, io, sync::Arc};
    use tokio::{sync::Mutex, task};

    #[derive(Debug, uniffi::Error)]
    #[uniffi(flat_error)]
    pub enum AudioError {
        Os(String),
    }

    impl fmt::Display for AudioError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Os(message) => f.write_str(message),
            }
        }
    }

    impl std::error::Error for AudioError {}

    struct RunningAudio {
        // Drop the listener and join its callbacks before releasing the directory inode.
        _server: Server,
        _endpoint: Endpoint,
    }

    // SAFETY: `RunningAudio` is owned exclusively behind `tokio::sync::Mutex` and only moved into
    // `spawn_blocking` for teardown, so `Server::drop` never overlaps across threads.
    unsafe impl Send for RunningAudio {}

    #[derive(uniffi::Object)]
    pub struct AudioServer {
        focus: Arc<FocusState>,
        wake: Arc<WakeEvent>,
        running: Arc<Mutex<Option<RunningAudio>>>,
        activity: Mutex<ActivityReceiver>,
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl AudioServer {
        #[uniffi::constructor]
        pub async fn open(path: String) -> Result<Arc<Self>, AudioError> {
            let focus = Arc::new(FocusState::new());
            let focus_for_server = Arc::clone(&focus);
            let (activity_tx, activity_rx) = activity::channel();
            let (running, wake) = task::spawn_blocking(move || {
                let path = CString::new(path).map_err(|error| {
                    AudioError::Os(format!("invalid audio socket path: {error}"))
                })?;
                let endpoint = Endpoint::reserve(&path).map_err(|error| {
                    AudioError::Os(format!("{}: {error}", path.to_string_lossy()))
                })?;
                let wake = Arc::new(WakeEvent::new().map_err(|error| {
                    AudioError::Os(format!("failed to create audio wakeup eventfd: {error}"))
                })?);
                let server = Server::start(&path, activity_tx, focus_for_server, Arc::clone(&wake))
                    .map_err(|errno| {
                        AudioError::Os(format!(
                            "{}: {} (errno {errno})",
                            path.to_string_lossy(),
                            io::Error::from_raw_os_error(errno)
                        ))
                    })?;
                Ok::<_, AudioError>((
                    RunningAudio {
                        _server: server,
                        _endpoint: endpoint,
                    },
                    wake,
                ))
            })
            .await
            .map_err(|error| AudioError::Os(format!("audio startup task failed: {error}")))??;

            Ok(Arc::new(Self {
                focus,
                wake,
                running: Arc::new(Mutex::new(Some(running))),
                activity: Mutex::new(activity_rx),
            }))
        }

        /// Suspends until playback demand or stream-start generation changes from the last
        /// observed state, returning `None` once the server shuts down.
        pub async fn next_activity(&self) -> Option<PlaybackActivity> {
            self.activity.lock().await.next().await
        }

        /// Applies the Android audio focus mode lock-free without blocking caller threads or
        /// entering PulseAudio's mainloop lock.
        pub async fn set_focus(&self, mode: FocusMode) {
            if self.focus.set(mode) {
                self.wake.signal();
            }
        }

        /// Idempotently stops PulseAudio, drains queued Oboe audio, and closes `next_activity()`.
        pub async fn shutdown(&self) {
            self.focus.close();
            let running = self.running.lock().await.take();
            if let Some(running) = running {
                let _ = task::spawn_blocking(move || drop(running)).await;
            }
        }
    }
}
