//! Host software TPM 2.0 runtime backed by `libtpms` and AndroidKeyStore persistence.

pub mod session;
pub mod snapshot;

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
pub use android_api::{NativeTpmSession, TpmError, TpmStateStore};

#[cfg(target_os = "android")]
mod android_api {
    use crate::session::{StateBackend, TpmServer};
    use std::sync::{Arc, Once};

    static LOG_INIT: Once = Once::new();

    #[derive(Debug, thiserror::Error, uniffi::Error)]
    #[uniffi(flat_error)]
    pub enum TpmError {
        #[error("{0}")]
        Message(String),
    }

    #[uniffi::export(with_foreign)]
    pub trait TpmStateStore: Send + Sync {
        fn load(&self, name: String) -> Result<Option<Vec<u8>>, TpmError>;
        fn store(&self, name: String, data: Vec<u8>) -> Result<(), TpmError>;
        fn delete(&self, name: String, must_exist: bool) -> Result<(), TpmError>;
        fn seal_checkpoint(&self, plaintext: Vec<u8>) -> Result<Vec<u8>, TpmError>;
        fn unseal_checkpoint(&self, ciphertext: Vec<u8>) -> Result<Vec<u8>, TpmError>;
    }

    struct ForeignBackend(Arc<dyn TpmStateStore>);

    impl StateBackend for ForeignBackend {
        fn load(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
            self.0.load(name.to_owned()).map_err(|e| e.to_string())
        }

        fn store(&self, name: &str, data: &[u8]) -> Result<(), String> {
            self.0
                .store(name.to_owned(), data.to_vec())
                .map_err(|e| e.to_string())
        }

        fn delete(&self, name: &str, must_exist: bool) -> Result<(), String> {
            self.0
                .delete(name.to_owned(), must_exist)
                .map_err(|e| e.to_string())
        }

        fn seal_checkpoint(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
            self.0
                .seal_checkpoint(plaintext.to_vec())
                .map_err(|e| e.to_string())
        }

        fn unseal_checkpoint(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
            self.0
                .unseal_checkpoint(ciphertext.to_vec())
                .map_err(|e| e.to_string())
        }
    }

    #[derive(uniffi::Object)]
    pub struct NativeTpmSession {
        server: TpmServer,
    }

    #[uniffi::export]
    impl NativeTpmSession {
        #[uniffi::constructor]
        pub fn open(
            socket_path: String,
            store: Arc<dyn TpmStateStore>,
        ) -> Result<Arc<Self>, TpmError> {
            LOG_INIT.call_once(|| {
                android_logger::init_once(
                    android_logger::Config::default()
                        .with_max_level(log::LevelFilter::Info)
                        .with_tag("AslTpm"),
                );
            });
            let backend: Arc<dyn StateBackend> = Arc::new(ForeignBackend(store));
            let server = TpmServer::open(socket_path, backend)
                .map_err(|err| TpmError::Message(err.to_string()))?;
            Ok(Arc::new(Self { server }))
        }

        pub fn shutdown(&self) {
            self.server.close();
        }
    }
}
