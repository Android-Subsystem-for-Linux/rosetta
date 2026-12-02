#![cfg(target_os = "android")]

#[cfg(feature = "pulse-server")]
mod endpoint;
mod output;
#[cfg(feature = "pulse-server")]
mod pulse;
mod ring;

#[cfg(feature = "pulse-server")]
uniffi::setup_scaffolding!();

#[cfg(feature = "pulse-server")]
pub use api::{AudioError, AudioServer, FocusMode, PlaybackActivity};

#[cfg(feature = "pulse-server")]
mod api {
    use crate::{endpoint::Endpoint, pulse::Server};
    use std::{ffi::CString, fmt, io, sync::Arc};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
    pub enum FocusMode {
        Suspend,
        Duck,
        Play,
    }

    #[uniffi::export(callback_interface)]
    pub trait PlaybackActivity: Send + Sync {
        fn on_activity(&self, active: bool);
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
        _endpoint: Endpoint,
    }

    // SAFETY: Server::set_focus serializes against the PA mainloop with pa_threaded_mainloop_lock,
    // and UniFFI drops AudioServer only after all method calls have returned.
    unsafe impl Send for AudioServer {}
    // SAFETY: Every &self operation on Server synchronizes via pa_threaded_mainloop_lock.
    unsafe impl Sync for AudioServer {}

    #[uniffi::export]
    impl AudioServer {
        #[uniffi::constructor]
        pub fn new(
            path: String,
            activity: Box<dyn PlaybackActivity>,
        ) -> Result<Arc<Self>, AudioError> {
            let path = CString::new(path)
                .map_err(|error| AudioError::Os(format!("invalid audio socket path: {error}")))?;
            let endpoint = Endpoint::reserve(&path)
                .map_err(|error| AudioError::Os(format!("{}: {error}", path.to_string_lossy())))?;
            let server = Server::start(&path, Arc::from(activity)).map_err(|errno| {
                AudioError::Os(format!(
                    "{}: {} (errno {errno})",
                    path.to_string_lossy(),
                    io::Error::from_raw_os_error(errno)
                ))
            })?;
            Ok(Arc::new(Self {
                server,
                _endpoint: endpoint,
            }))
        }

        pub fn set_focus(&self, mode: FocusMode) {
            self.server.set_focus(mode);
        }
    }
}
