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
pub mod virtual_dir;

#[cfg(test)]
mod tests;

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
mod android_ffi {
    use std::{
        collections::HashMap,
        os::fd::{FromRawFd, OwnedFd},
        path::PathBuf,
        sync::{Arc, Once},
    };

    use crate::{
        backend::{ExternalEpSpec, OrtEngine},
        server::InferenceServer,
        virtual_dir::{
            VirtualDirEntry, VirtualTarZstMountSpec, mount_global, unmount_all_global,
            unmount_global,
        },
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
    pub struct VirtualDirEntrySpec {
        pub name: String,
        pub uncompressed_size: u64,
    }

    /// Mounts a read-only `.tar.zst` virtual directory served via ByteHook PLT interception.
    ///
    /// Takes sole ownership of `archive_fd` (detached by Kotlin via `ParcelFileDescriptor.detachFd`)
    /// immediately so any validation or hook failure still closes the descriptor cleanly.
    #[uniffi::export]
    pub fn mount_virtual_tar_zst_dir(
        mount_prefix: String,
        archive_fd: i32,
        archive_offset: u64,
        archive_length: u64,
        zstd_window_log_max: u32,
        caller_lib_prefixes: Vec<String>,
        entries: Vec<VirtualDirEntrySpec>,
    ) -> Result<u64, InferenceError> {
        init_logger();
        if archive_fd < 0 {
            return Err(InferenceError::Failed {
                detail: format!("negative archive_fd {archive_fd} for mount {mount_prefix}"),
            });
        }
        // SAFETY: `archive_fd >= 0` was just validated and Kotlin transferred sole ownership via
        // `ParcelFileDescriptor.detachFd()`. Wrapping immediately guarantees closure on any error.
        let owned_fd = unsafe { OwnedFd::from_raw_fd(archive_fd) };
        let spec = VirtualTarZstMountSpec {
            mount_prefix,
            archive_fd: owned_fd,
            archive_offset,
            archive_length,
            zstd_window_log_max,
            caller_lib_prefixes,
            entries: entries
                .into_iter()
                .map(|e| VirtualDirEntry {
                    name: e.name,
                    uncompressed_size: e.uncompressed_size,
                })
                .collect(),
        };
        mount_global(spec).map_err(|detail| InferenceError::Failed { detail })
    }

    #[uniffi::export]
    pub fn unmount_virtual_dir(mount_id: u64) {
        unmount_global(mount_id);
    }

    #[derive(uniffi::Object)]
    pub struct NativeInferenceServer {
        inner: InferenceServer,
    }

    impl Drop for NativeInferenceServer {
        fn drop(&mut self) {
            unmount_all_global();
        }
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

        pub fn shutdown(&self) {
            self.inner.shutdown();
            unmount_all_global();
        }
    }
}
