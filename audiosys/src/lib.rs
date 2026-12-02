#![cfg(target_os = "android")]

#[cfg(feature = "pulse-server")]
mod activity;
#[cfg(feature = "pulse-server")]
mod endpoint;
mod output;
#[cfg(feature = "pulse-server")]
mod pulse;
mod ring;

#[cfg(feature = "pulse-server")]
uniffi::setup_scaffolding!();

#[cfg(feature = "pulse-server")]
pub use api::{AudioError, AudioServer, FocusMode};

#[cfg(feature = "pulse-server")]
mod api {
    use crate::{activity::ActivitySignal, endpoint::Endpoint, pulse::Server};
    use std::{ffi::CString, fmt, io, sync::Arc};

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

    #[derive(uniffi::Object)]
    pub struct AudioServer {
        // Drop the listener and join its callbacks before releasing the directory inode.
        server: Box<Server>,
        activity: Arc<ActivitySignal>,
        _endpoint: Endpoint,
    }

    // SAFETY: Server::set_focus serializes against the PA mainloop with pa_threaded_mainloop_lock,
    // ActivitySignal synchronizes via Mutex, and UniFFI drops AudioServer only after all method
    // calls (including active RustFutures) have completed or been freed.
    unsafe impl Send for AudioServer {}
    // SAFETY: Every &self operation on Server synchronizes via pa_threaded_mainloop_lock and
    // ActivitySignal synchronizes via Mutex.
    unsafe impl Sync for AudioServer {}

    #[uniffi::export]
    impl AudioServer {
        #[uniffi::constructor]
        pub fn new(path: String) -> Result<Arc<Self>, AudioError> {
            let path = CString::new(path)
                .map_err(|error| AudioError::Os(format!("invalid audio socket path: {error}")))?;
            let endpoint = Endpoint::reserve(&path)
                .map_err(|error| AudioError::Os(format!("{}: {error}", path.to_string_lossy())))?;
            let activity = Arc::new(ActivitySignal::new());
            let server = Server::start(&path, Arc::clone(&activity)).map_err(|errno| {
                AudioError::Os(format!(
                    "{}: {} (errno {errno})",
                    path.to_string_lossy(),
                    io::Error::from_raw_os_error(errno)
                ))
            })?;
            Ok(Arc::new(Self {
                server,
                activity,
                _endpoint: endpoint,
            }))
        }

        /// Suspends until playback demand changes from the last observed state, returning `None`
        /// once the server shuts down.
        pub async fn next_activity(&self) -> Option<bool> {
            self.activity.next().await
        }

        pub fn set_focus(&self, mode: FocusMode) {
            self.server.set_focus(mode);
        }
    }
}
