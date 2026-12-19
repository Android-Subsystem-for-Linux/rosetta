//! Host Android Bluetooth native protocol service (`libasl.bluetooth.so`).
//!
//! Serves Sentry `AF_BLUETOOTH` clients over P2P D-Bus (`dev.asl.Bluetooth1` on
//! `<dataDir>/run/bluetooth/bt.sock`) with `SCM_RIGHTS` `SOCK_SEQPACKET` data channels,
//! BlueZ 5.88 LGPL-2.1+ shared ATT/GATT (`libbluez_shared.so`), MGMT 1.19, read-only SDP,
//! and BLE AD parsing, calling directly into Kotlin `BluetoothTrade` via UniFFI 0.33
//! `BluetoothHost` async trait.

pub mod ble_ad;
mod bluez_att;
pub mod dbus_iface;
pub mod gatt_client;
pub mod gatt_db;
pub mod gatt_server;
pub mod mgmt;
pub mod sdp;
pub mod server;
pub mod session;
pub mod stream;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_e2e;
pub mod types;

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
pub use android_api::NativeBluetoothSession;
#[cfg(target_os = "android")]
pub use types::{
    BluetoothError, BluetoothHost, NativeAdapterInfo, NativeAdvertiseData, NativeAdvertisingParams,
    NativeBondedDevice, NativeDeviceFound, NativeGattCharacteristic, NativeGattDatabase,
    NativeGattDescriptor, NativeGattReadResult, NativeGattServerRequest, NativeGattService,
    NativeGattSessionInfo, NativeManufacturerDataEntry, NativeServiceDataEntry, NativeStreamHandle,
    NativeStreamReady,
};

#[cfg(target_os = "android")]
mod android_api {
    use std::{
        path::PathBuf,
        sync::{Arc, Once, OnceLock, RwLock},
    };

    use tokio::runtime::{Builder, Runtime};

    use crate::{
        server::BluetoothServer,
        types::{
            BluetoothError, BluetoothHost, NativeAdapterInfo, NativeDeviceFound,
            NativeGattServerRequest, read_unpoison, write_unpoison,
        },
    };

    static LOGGER_INIT: Once = Once::new();
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();

    fn init_logger() {
        LOGGER_INIT.call_once(|| {
            android_logger::init_once(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Info)
                    .with_tag("BluetoothNative"),
            );
        });
    }

    fn runtime() -> Result<&'static Runtime, BluetoothError> {
        if let Some(rt) = RUNTIME.get() {
            return Ok(rt);
        }
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("asl-bt-tokio")
            .enable_all()
            .build()
            .map_err(|e| BluetoothError::failed(format!("tokio runtime: {e}")))?;
        let _ = RUNTIME.set(rt);
        RUNTIME
            .get()
            .ok_or_else(|| BluetoothError::failed("tokio runtime unavailable"))
    }

    #[derive(uniffi::Object)]
    pub struct NativeBluetoothSession {
        server: RwLock<Option<Arc<BluetoothServer>>>,
    }

    impl NativeBluetoothSession {
        fn current_server(&self) -> Option<Arc<BluetoothServer>> {
            read_unpoison(&self.server).clone()
        }
    }

    #[uniffi::export(async_runtime = "tokio")]
    impl NativeBluetoothSession {
        #[uniffi::constructor]
        pub fn open(
            socket_path: String,
            initial_adapter: NativeAdapterInfo,
            host: Arc<dyn BluetoothHost>,
        ) -> Result<Arc<Self>, BluetoothError> {
            init_logger();
            let rt = runtime()?;
            let srv = BluetoothServer::start(
                PathBuf::from(socket_path),
                initial_adapter,
                host,
                rt.handle(),
            )
            .map_err(BluetoothError::failed)?;
            Ok(Arc::new(Self {
                server: RwLock::new(Some(srv)),
            }))
        }

        #[expect(
            clippy::needless_pass_by_value,
            reason = "UniFFI record ABI requires owned values"
        )]
        pub fn push_adapter_changed(&self, info: NativeAdapterInfo) {
            if let Some(srv) = self.current_server() {
                srv.push_adapter_changed(&info);
            }
        }

        #[expect(
            clippy::needless_pass_by_value,
            reason = "UniFFI record ABI requires owned values"
        )]
        pub fn push_device_found(&self, session_id: &str, event: NativeDeviceFound) {
            if let Some(srv) = self.current_server() {
                srv.push_device_found(session_id, &event);
            }
        }

        pub fn push_discovery_changed(
            &self,
            session_id: &str,
            discovering: bool,
            transport_mask: u32,
        ) {
            if let Some(srv) = self.current_server() {
                srv.push_discovery_changed(session_id, discovering, transport_mask);
            }
        }

        pub fn push_bond_changed(&self, address: &str, address_type: u8, bonded: bool) {
            if let Some(srv) = self.current_server() {
                srv.push_bond_changed(address, address_type, bonded);
            }
        }

        pub fn push_gatt_notification(
            &self,
            session_id: &str,
            conn_id: &str,
            value_handle: u32,
            data: Vec<u8>,
            indication: bool,
        ) {
            if let Some(srv) = self.current_server() {
                srv.push_gatt_notification(session_id, conn_id, value_handle, data, indication);
            }
        }

        pub fn push_gatt_disconnected(&self, session_id: &str, conn_id: &str, reason: u32) {
            if let Some(srv) = self.current_server() {
                srv.push_gatt_disconnected(session_id, conn_id, reason);
            }
        }

        pub fn push_peripheral_connection(
            &self,
            session_id: &str,
            address: &str,
            address_type: u8,
            connected: bool,
        ) {
            if let Some(srv) = self.current_server() {
                srv.push_peripheral_connection(session_id, address, address_type, connected);
            }
        }

        pub fn push_gatt_server_request(&self, session_id: &str, req: NativeGattServerRequest) {
            if let Some(srv) = self.current_server() {
                srv.push_gatt_server_request(session_id, req);
            }
        }

        pub fn push_incoming_stream(
            &self,
            listener_id: u64,
            incoming_id: u64,
            peer_address: &str,
            peer_addr_type: u8,
            mtu: u32,
        ) {
            if let Some(srv) = self.current_server() {
                srv.push_incoming_stream(
                    listener_id,
                    incoming_id,
                    peer_address,
                    peer_addr_type,
                    mtu,
                );
            }
        }

        pub fn active_session_count(&self) -> u32 {
            self.current_server()
                .map_or(0, |srv| srv.active_session_count())
        }

        /// Stops the P2P D-Bus server, reactor, and explicitly drops `Arc<dyn BluetoothHost>`
        /// so Kotlin <-> Rust references do not leak across Trade lifecycles.
        pub async fn shutdown(&self) {
            let srv = write_unpoison(&self.server).take();
            if let Some(srv) = srv {
                srv.shutdown().await;
            }
        }
    }
}
