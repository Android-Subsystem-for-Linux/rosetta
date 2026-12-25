//! Host Android USB passthrough service (`libasl.usb.so`) exposing `dev.asl.Usb1`
//! over P2P D-Bus with `SCM_RIGHTS` delivery of real Linux `usbdevfs` file descriptors.

pub mod descriptors;
pub mod protocol;
pub mod server;
pub mod state;
#[cfg(test)]
mod tests;

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
pub use android_api::NativeUsbSession;
pub use protocol::{
    NativeUsbConfig, NativeUsbDeviceSnapshot, NativeUsbEndpoint, NativeUsbFd, NativeUsbInterface,
    NativeUsbOpenResult, UsbError, UsbHost,
};

#[cfg(target_os = "android")]
mod android_api {
    use std::path::PathBuf;
    use std::sync::{Arc, Once, RwLock};

    use asl_foundation::sync::RwLockUnpoisonExt;

    use crate::protocol::{NativeUsbDeviceSnapshot, UsbError, UsbHost};
    use crate::server::UsbServer;

    static LOG_INIT: Once = Once::new();

    #[derive(uniffi::Object)]
    pub struct NativeUsbSession {
        server: RwLock<Option<Arc<UsbServer>>>,
    }

    impl NativeUsbSession {
        fn current_server(&self) -> Option<Arc<UsbServer>> {
            self.server.read_unpoison().clone()
        }
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl NativeUsbSession {
        #[uniffi::constructor]
        pub async fn open(
            socket_path: String,
            initial_devices: Vec<NativeUsbDeviceSnapshot>,
            host: Arc<dyn UsbHost>,
        ) -> Result<Arc<Self>, UsbError> {
            LOG_INIT.call_once(|| {
                android_logger::init_once(
                    android_logger::Config::default()
                        .with_max_level(log::LevelFilter::Info)
                        .with_tag("AslUsb"),
                );
            });
            let server = UsbServer::start_on(
                PathBuf::from(socket_path),
                initial_devices,
                host,
                &tokio::runtime::Handle::current(),
            )
            .map_err(|err| UsbError::Io {
                reason: format!("start usb dbus server: {err}"),
            })?;
            Ok(Arc::new(Self {
                server: RwLock::new(Some(Arc::new(server))),
            }))
        }

        pub fn on_device_attached(&self, device: NativeUsbDeviceSnapshot) {
            if let Some(srv) = self.current_server() {
                srv.on_device_attached(device);
            }
        }

        pub fn on_device_detached(&self, device_id: u32) {
            if let Some(srv) = self.current_server() {
                srv.on_device_detached(device_id);
            }
        }

        pub async fn shutdown(&self) {
            let server = self.server.write_unpoison().take();
            if let Some(srv) = server {
                srv.shutdown().await;
            }
        }
    }
}
