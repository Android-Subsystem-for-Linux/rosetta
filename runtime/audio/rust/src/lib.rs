#[cfg(all(feature = "pulse-server", any(test, target_os = "android")))]
mod activity;
#[cfg(target_os = "android")]
mod callback_slot;
#[cfg(all(feature = "pulse-server", any(test, target_os = "android")))]
mod capture_ring;
#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod endpoint;
#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod input;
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
pub use activity::{CaptureDemand, FocusMode, PlaybackActivity};
#[cfg(all(target_os = "android", feature = "pulse-server"))]
pub use api::{AudioCallbacks, AudioError, AudioServer};

#[cfg(all(target_os = "android", feature = "pulse-server"))]
mod api {
    use crate::{
        activity::{
            self, ActivityReceiver, CaptureAuth, CaptureDemand, CaptureDemandReceiver, FocusMode,
            FocusState, PlaybackActivity, ServerActivity,
        },
        endpoint::Endpoint,
        pulse::Server,
        wake::WakeEvent,
    };
    use std::{ffi::CString, io, sync::Arc};
    use tokio::{sync::Mutex, task};

    #[derive(Debug, thiserror::Error, uniffi::Error)]
    #[uniffi(flat_error)]
    pub enum AudioError {
        #[error("{0}")]
        Os(String),
    }

    #[uniffi::export(with_foreign)]
    pub trait AudioCallbacks: Send + Sync {
        fn has_record_audio_permission(&self) -> bool;
    }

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
        playback_wake: Arc<WakeEvent>,
        capture_auth: Arc<CaptureAuth>,
        capture_wake: Arc<WakeEvent>,
        server_activity: Arc<ServerActivity>,
        running: Arc<Mutex<Option<RunningAudio>>>,
        activity: Mutex<ActivityReceiver>,
        capture_demand: Mutex<CaptureDemandReceiver>,
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl AudioServer {
        #[uniffi::constructor]
        pub async fn open(
            path: String,
            callbacks: Arc<dyn AudioCallbacks>,
        ) -> Result<Arc<Self>, AudioError> {
            let focus = Arc::new(FocusState::new());
            let focus_for_server = Arc::clone(&focus);
            let capture_auth = Arc::new(CaptureAuth::new());
            let capture_auth_for_server = Arc::clone(&capture_auth);
            let server_activity = Arc::new(ServerActivity::new());
            let server_activity_for_server = Arc::clone(&server_activity);
            let (activity_tx, activity_rx) = activity::channel(Arc::clone(&server_activity));
            let (capture_demand_tx, capture_demand_rx) =
                activity::capture_channel(Arc::clone(&server_activity));
            let (running, playback_wake, capture_wake) = task::spawn_blocking(move || {
                let path = CString::new(path).map_err(|error| {
                    AudioError::Os(format!("invalid audio socket path: {error}"))
                })?;
                let endpoint = Endpoint::reserve(&path).map_err(|error| {
                    AudioError::Os(format!("{}: {error}", path.to_string_lossy()))
                })?;
                let playback_wake = Arc::new(WakeEvent::new().map_err(|error| {
                    AudioError::Os(format!("failed to create playback wakeup eventfd: {error}"))
                })?);
                let capture_wake = Arc::new(WakeEvent::new().map_err(|error| {
                    AudioError::Os(format!("failed to create capture wakeup eventfd: {error}"))
                })?);
                let server = Server::start(
                    &path,
                    activity_tx,
                    capture_demand_tx,
                    server_activity_for_server,
                    focus_for_server,
                    Arc::clone(&playback_wake),
                    capture_auth_for_server,
                    Arc::clone(&capture_wake),
                    callbacks,
                )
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
                    playback_wake,
                    capture_wake,
                ))
            })
            .await
            .map_err(|error| AudioError::Os(format!("audio startup task failed: {error}")))??;

            Ok(Arc::new(Self {
                focus,
                playback_wake,
                capture_auth,
                capture_wake,
                server_activity,
                running: Arc::new(Mutex::new(Some(running))),
                activity: Mutex::new(activity_rx),
                capture_demand: Mutex::new(capture_demand_rx),
            }))
        }

        /// Returns `true` when no PulseAudio clients are connected and neither playback nor
        /// capture is active, allowing pressure reclamation without interrupting active audio.
        pub fn is_idle(&self) -> bool {
            self.server_activity.is_idle()
        }

        /// Suspends until playback demand or stream-start generation changes from the last
        /// observed state, returning `None` once the server shuts down.
        pub async fn next_activity(&self) -> Option<PlaybackActivity> {
            self.activity.lock().await.next().await
        }

        /// Suspends until capture demand or activation generation changes from the last observed
        /// state, returning `None` once the server shuts down.
        pub async fn next_capture_demand(&self) -> Option<CaptureDemand> {
            self.capture_demand.lock().await.next().await
        }

        /// Applies the Android audio focus mode lock-free without blocking caller threads or
        /// entering PulseAudio's mainloop lock.
        pub async fn set_focus(&self, mode: FocusMode) {
            if self.focus.set(mode) {
                self.playback_wake.signal();
            }
        }

        /// Applies Android's microphone authorization decision lock-free. Passing `false` closes
        /// any active Oboe input stream immediately and disconnects all capture streams attached
        /// to `asl_input`.
        pub fn set_capture_authorized(&self, authorized: bool) {
            if self.capture_auth.set_authorized(authorized) {
                self.capture_wake.signal();
            }
        }

        /// Idempotently stops PulseAudio, drains queued Oboe playback, closes capture immediately,
        /// and closes `next_activity()`.
        pub async fn shutdown(&self) {
            self.focus.close();
            self.capture_auth.close();
            self.capture_wake.signal();
            let running = self.running.lock().await.take();
            if let Some(running) = running {
                let _ = task::spawn_blocking(move || drop(running)).await;
            }
        }
    }
}
