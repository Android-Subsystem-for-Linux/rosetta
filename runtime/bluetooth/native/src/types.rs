//! Shared domain types, `NativeStreamHandle` UniFFI object, and `BluetoothHost` async callback trait.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::session::StreamRelay;

pub fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn read_unpoison<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(PoisonError::into_inner)
}

pub fn write_unpoison<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(PoisonError::into_inner)
}

pub const DEFAULT_CONTROLLER_ADDR: [u8; 6] = [0x01, 0x00, 0x4C, 0x53, 0x41, 0x02];
pub const DEFAULT_CONTROLLER_NAME: &str = "ASL Virtual Bluetooth";
pub const DEFAULT_SHORT_NAME: &str = "ASL-BT";
pub const SPP_UUID: &str = "00001101-0000-1000-8000-00805f9b34fb";

pub const ADDR_TYPE_BREDR: u8 = 0;
pub const ADDR_TYPE_LE_PUBLIC: u8 = 1;
pub const ADDR_TYPE_LE_RANDOM: u8 = 2;

pub const TRANSPORT_RFCOMM: u8 = 0;
pub const TRANSPORT_L2CAP_LE: u8 = 1;

pub const ADAPTER_FLAG_AVAILABLE: u16 = 1 << 0;
pub const ADAPTER_FLAG_POWERED: u16 = 1 << 1;
pub const ADAPTER_FLAG_PERMISSION_GRANTED: u16 = 1 << 2;
pub const ADAPTER_FLAG_LE_SUPPORTED: u16 = 1 << 3;

#[derive(Debug, thiserror::Error)]
#[cfg_attr(target_os = "android", derive(uniffi::Error))]
pub enum BluetoothError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl BluetoothError {
    pub fn failed(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeBondedDevice {
    pub address: String,
    pub address_type: u8,
    pub name: String,
    pub class_of_device: u32,
    pub uuids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeAdapterInfo {
    pub address: String,
    pub name: String,
    pub available: bool,
    pub powered: bool,
    pub permission_granted: bool,
    pub le_supported: bool,
    pub le_peripheral_supported: bool,
    pub discovering: bool,
    pub discoverable: bool,
    pub class_of_device: u32,
    pub bonded_devices: Vec<NativeBondedDevice>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeDeviceFound {
    pub address: String,
    pub address_type: u8,
    pub rssi: i32,
    pub flags: u32,
    pub eir_data: Vec<u8>,
    pub connectable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattDescriptor {
    pub handle: u32,
    pub uuid: String,
    pub permissions: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattCharacteristic {
    pub declaration_handle: u32,
    pub value_handle: u32,
    pub uuid: String,
    pub properties: u32,
    pub permissions: u32,
    pub instance_id: u32,
    pub descriptors: Vec<NativeGattDescriptor>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattService {
    pub start_handle: u32,
    pub end_handle: u32,
    pub uuid: String,
    pub primary: bool,
    pub instance_id: u32,
    pub characteristics: Vec<NativeGattCharacteristic>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattDatabase {
    pub services: Vec<NativeGattService>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattSessionInfo {
    pub conn_id: String,
    pub mtu: u32,
    pub database: NativeGattDatabase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattReadResult {
    pub att_status: u32,
    pub value: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeServiceDataEntry {
    pub uuid: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeManufacturerDataEntry {
    pub manufacturer_id: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeAdvertiseData {
    pub service_uuids: Vec<String>,
    pub service_data: Vec<NativeServiceDataEntry>,
    pub manufacturer_data: Vec<NativeManufacturerDataEntry>,
    pub include_device_name: bool,
    pub include_tx_power: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeAdvertisingParams {
    pub instance: u32,
    pub enabled: bool,
    pub connectable: bool,
    pub scannable: bool,
    pub adv_data: NativeAdvertiseData,
    pub scan_rsp_data: NativeAdvertiseData,
    pub timeout_seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeGattServerRequest {
    pub request_id: u32,
    pub remote_address: String,
    pub remote_address_type: u8,
    pub handle: u32,
    pub offset: u32,
    /// `0` = Read, `1` = Write, `2` = ExecuteWrite.
    pub op_kind: u8,
    pub value: Vec<u8>,
    pub response_needed: bool,
    pub prepared_write: bool,
    pub execute_commit: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeStreamReady {
    pub mtu: u32,
    pub peer_address: String,
    pub peer_address_type: u8,
}

/// First-class UniFFI handle to one bidirectional RFCOMM/LE-CoC stream relay.
/// Raw Unix `SOCK_SEQPACKET` FD ownership stays strictly inside Rust.
#[cfg_attr(target_os = "android", derive(uniffi::Object))]
pub struct NativeStreamHandle {
    relay: Arc<StreamRelay>,
}

impl NativeStreamHandle {
    pub(crate) fn new(relay: Arc<StreamRelay>) -> Arc<Self> {
        Arc::new(Self { relay })
    }
}

#[cfg_attr(target_os = "android", uniffi::export(async_runtime = "tokio"))]
impl NativeStreamHandle {
    pub async fn recv(&self) -> Option<Vec<u8>> {
        self.relay.recv_for_host().await
    }

    pub async fn send(&self, data: Vec<u8>) -> bool {
        self.relay.send_from_host(data).await
    }

    pub fn close_stream(&self) {
        self.relay.close();
    }
}

impl Drop for NativeStreamHandle {
    fn drop(&mut self) {
        self.relay.close();
    }
}

/// Async foreign callback trait implemented directly by Kotlin `BluetoothTrade`.
#[cfg_attr(target_os = "android", uniffi::export(with_foreign))]
#[async_trait::async_trait]
pub trait BluetoothHost: Send + Sync {
    fn on_active_sessions_changed(&self, count: u32);

    async fn set_discovery(
        &self,
        session_id: String,
        enabled: bool,
        transport_mask: u32,
    ) -> Result<(), BluetoothError>;

    async fn create_bond(
        &self,
        session_id: String,
        address: String,
        address_type: u8,
    ) -> Result<(), BluetoothError>;

    async fn fetch_uuids(
        &self,
        session_id: String,
        address: String,
        address_type: u8,
    ) -> Result<Vec<String>, BluetoothError>;

    async fn gatt_connect(
        &self,
        session_id: String,
        address: String,
        address_type: u8,
    ) -> Result<NativeGattSessionInfo, BluetoothError>;

    fn gatt_disconnect(&self, session_id: String, conn_id: String);

    async fn gatt_read(
        &self,
        session_id: String,
        conn_id: String,
        handle: u32,
    ) -> NativeGattReadResult;

    async fn gatt_write(
        &self,
        session_id: String,
        conn_id: String,
        handle: u32,
        value: Vec<u8>,
        without_response: bool,
    ) -> u32;

    async fn gatt_set_notify(
        &self,
        session_id: String,
        conn_id: String,
        value_handle: u32,
        notify: bool,
        indicate: bool,
    ) -> u32;

    async fn set_advertising(
        &self,
        session_id: String,
        params: NativeAdvertisingParams,
    ) -> Result<(), BluetoothError>;

    async fn sync_gatt_server(
        &self,
        session_id: String,
        database: NativeGattDatabase,
    ) -> Result<(), BluetoothError>;

    fn gatt_server_reply(
        &self,
        session_id: String,
        request_id: u32,
        att_status: u32,
        value: Vec<u8>,
    );

    fn gatt_server_notify(
        &self,
        session_id: String,
        remote_address: String,
        value_handle: u32,
        value: Vec<u8>,
        indication: bool,
    );

    #[expect(
        clippy::too_many_arguments,
        reason = "UniFFI trait method matching Android BluetoothSocket open parameters"
    )]
    async fn open_stream(
        &self,
        session_id: String,
        transport: u8,
        address: String,
        uuid: String,
        psm: u32,
        secure: bool,
        stream: Arc<NativeStreamHandle>,
    ) -> Result<NativeStreamReady, BluetoothError>;

    async fn listen_stream(
        &self,
        session_id: String,
        listener_id: u64,
        transport: u8,
        uuid: String,
        service_name: String,
        secure: bool,
    ) -> Result<u32, BluetoothError>;

    fn close_listener(&self, session_id: String, listener_id: u64);

    async fn accept_stream(
        &self,
        session_id: String,
        incoming_id: u64,
        stream: Arc<NativeStreamHandle>,
    ) -> Result<(), BluetoothError>;

    fn release_session(&self, session_id: String);
}

/// Converts canonical `"AA:BB:CC:DD:EE:FF"` to Linux kernel LE wire `bdaddr_t`.
pub fn parse_bdaddr(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = s.trim().split(':');
    for i in 0..6 {
        let p = parts.next()?;
        if p.len() != 2 {
            return None;
        }
        out[5 - i] = u8::from_str_radix(p, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Formats Linux kernel LE wire `bdaddr_t` as uppercase `"AA:BB:CC:DD:EE:FF"`.
pub fn format_bdaddr(addr: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        addr[5], addr[4], addr[3], addr[2], addr[1], addr[0]
    )
}
