#[cfg(all(feature = "pulse-server", any(test, target_os = "android")))]
mod activity;
#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod endpoint;
#[cfg(target_os = "android")]
mod oboe;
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

#[global_allocator]
static GLOBAL_ALLOCATOR: rosetta_mimalloc::MiMalloc = rosetta_mimalloc::MiMalloc;

#[cfg(all(target_os = "android", feature = "pulse-server"))]
uniffi::setup_scaffolding!();

#[cfg(all(target_os = "android", feature = "pulse-server"))]
pub use activity::PlaybackActivity;
#[cfg(all(target_os = "android", feature = "pulse-server"))]
pub use api::{AudioError, AudioServer, FocusMode};

#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod api {
    use crate::{
        activity::{self, ActivityReceiver, PlaybackActivity},
        endpoint::Endpoint,
        pulse::Server,
    };
    use std::{ffi::CString, fmt, io, sync::Arc};
    use tokio::{sync::Mutex, task};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
    pub enum FocusMode {
        Suspend,
        Duck,
        Play,
    }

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
        server: Server,
        _endpoint: Endpoint,
    }

    // SAFETY: `RunningAudio` is held exclusively behind `tokio::sync::Mutex`, so `Server::set_focus`
    // and `Server::drop` never overlap across threads; PA's mainloop lock further serializes against
    // the internal PulseAudio thread.
    unsafe impl Send for RunningAudio {}

    #[derive(uniffi::Object)]
    pub struct AudioServer {
        running: Arc<Mutex<Option<RunningAudio>>>,
        activity: Mutex<ActivityReceiver>,
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl AudioServer {
        #[uniffi::constructor]
        pub async fn open(path: String) -> Result<Arc<Self>, AudioError> {
            let (activity_tx, activity_rx) = activity::channel();
            let running = task::spawn_blocking(move || {
                let path = CString::new(path).map_err(|error| {
                    AudioError::Os(format!("invalid audio socket path: {error}"))
                })?;
                let endpoint = Endpoint::reserve(&path).map_err(|error| {
                    AudioError::Os(format!("{}: {error}", path.to_string_lossy()))
                })?;
                let server = Server::start(&path, activity_tx).map_err(|errno| {
                    AudioError::Os(format!(
                        "{}: {} (errno {errno})",
                        path.to_string_lossy(),
                        io::Error::from_raw_os_error(errno)
                    ))
                })?;
                Ok::<_, AudioError>(RunningAudio {
                    server,
                    _endpoint: endpoint,
                })
            })
            .await
            .map_err(|error| AudioError::Os(format!("audio startup task failed: {error}")))??;

            Ok(Arc::new(Self {
                running: Arc::new(Mutex::new(Some(running))),
                activity: Mutex::new(activity_rx),
            }))
        }

        /// Suspends until playback demand or stream-start generation changes from the last
        /// observed state, returning `None` once the server shuts down.
        pub async fn next_activity(&self) -> Option<PlaybackActivity> {
            self.activity.lock().await.next().await
        }

        /// Applies the Android audio focus mode without blocking caller threads.
        pub async fn set_focus(&self, mode: FocusMode) {
            let guard = Arc::clone(&self.running).lock_owned().await;
            if guard.is_none() {
                return;
            }
            let _ = task::spawn_blocking(move || {
                if let Some(running) = guard.as_ref() {
                    running.server.set_focus(mode);
                }
            })
            .await;
        }

        /// Idempotently stops PulseAudio, drains queued Oboe audio, and closes `next_activity()`.
        pub async fn shutdown(&self) {
            let running = self.running.lock().await.take();
            if let Some(running) = running {
                let _ = task::spawn_blocking(move || drop(running)).await;
            }
        }
    }
}
