// Licensed under GNU AGPL-3.0 with the Hardware Acceleration Runtime Linking Exception;
// see LICENSE and LICENSE-EXCEPTION in the repository root.

//! Host inference native library (`libasl.inference.so`) serving standard KServe v2 / Triton
//! gRPC endpoints per container over isolated Unix domain sockets, paired with host-only P2P
//! D-Bus (`dev.asl.Inference1` + `dev.asl.Shm1` / `dev.asl.ShmSink1`) for zero-copy `/dev/shm`.

pub mod backend;
pub mod ep_cache;
pub mod grpc_service;
pub mod infer;
pub mod proto;
pub mod repo;
pub mod server;
pub mod shm;
pub mod tensor;

#[cfg(test)]
mod tests;

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
mod android_ffi {
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{Arc, Once},
    };

    use crate::{
        backend::{ExternalEpSpec, OrtEngine},
        server::InferenceServer,
    };

    static LOGGER_INIT: Once = Once::new();

    fn init_logger() {
        LOGGER_INIT.call_once(|| {
            android_logger::init_once(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Info)
                    .with_tag("AslInference"),
            );
        });
    }

    #[derive(Debug, thiserror::Error, uniffi::Error)]
    pub enum InferenceError {
        #[error("{detail}")]
        Failed { detail: String },
    }

    #[derive(Clone, Debug, uniffi::Record)]
    pub struct ExternalBackendSpec {
        pub id: String,
        pub ep_name: String,
        pub library_path: String,
        pub priority: i32,
        pub options: HashMap<String, String>,
        pub ep_context_cache_dir: String,
    }

    #[derive(Clone, Debug, uniffi::Record)]
    pub struct InferenceCapabilities {
        pub ort_library_path: String,
        pub backends: Vec<String>,
    }

    #[derive(uniffi::Object)]
    pub struct NativeInferenceServer {
        inner: InferenceServer,
    }

    #[uniffi::export]
    pub fn open_inference_server(
        ort_library_path: String,
        external_backends: Vec<ExternalBackendSpec>,
    ) -> Result<Arc<NativeInferenceServer>, InferenceError> {
        init_logger();
        let eps = external_backends
            .into_iter()
            .map(|b| ExternalEpSpec {
                id: b.id,
                ep_name: b.ep_name,
                library_path: b.library_path,
                priority: b.priority,
                options: b.options,
                ep_context_cache_dir: (!b.ep_context_cache_dir.trim().is_empty())
                    .then(|| PathBuf::from(b.ep_context_cache_dir)),
            })
            .collect();
        let engine = Arc::new(OrtEngine::new(PathBuf::from(ort_library_path), eps));
        let inner = InferenceServer::start(engine).map_err(|err| InferenceError::Failed {
            detail: format!("start inference server: {err}"),
        })?;
        Ok(Arc::new(NativeInferenceServer { inner }))
    }

    #[uniffi::export]
    impl NativeInferenceServer {
        pub fn bind_container(
            &self,
            container_key: String,
            grpc_socket_path: String,
            dbus_socket_path: String,
            models_dir: String,
            staging_dir: String,
        ) -> Result<(), InferenceError> {
            self.inner
                .bind_container(
                    container_key,
                    PathBuf::from(grpc_socket_path),
                    PathBuf::from(dbus_socket_path),
                    PathBuf::from(models_dir),
                    PathBuf::from(staging_dir),
                )
                .map_err(|err| InferenceError::Failed {
                    detail: format!("bind_container failed: {err}"),
                })
        }

        pub fn unbind_container(&self, container_key: String) {
            self.inner.unbind_container(&container_key);
        }

        pub fn is_idle(&self) -> bool {
            self.inner.is_idle()
        }

        pub fn trim(&self) {
            self.inner.trim();
        }

        pub fn capabilities(&self) -> InferenceCapabilities {
            let caps = self.inner.capabilities();
            InferenceCapabilities {
                ort_library_path: caps.ort_library_path,
                backends: caps.backends,
            }
        }

        pub fn shutdown(&self) {
            self.inner.shutdown();
        }
    }
}
