//! Canonical `dev.asl.Bluetooth1` P2P D-Bus contract.

#![expect(
    clippy::too_many_arguments,
    reason = "D-Bus dev.asl.Bluetooth1.Connect wire signature and generated BluetoothProxy"
)]

use std::sync::Arc;

use zbus::{OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

pub const BLUETOOTH_OBJECT_PATH: &str = "/dev/asl/Bluetooth";
pub const BLUETOOTH_INTERFACE_NAME: &str = "dev.asl.Bluetooth1";

#[async_trait::async_trait]
pub trait BluetoothService: Send + Sync + 'static {
    async fn get_adapter_info(&self) -> (Vec<u8>, u16, u16);
    async fn get_conn_list(&self) -> Vec<(Vec<u8>, u8, u8)>;
    async fn hci_dev_ctl(&self, ctl: u8) -> asl_dbus::Result<()>;
    async fn open_mgmt(&self) -> asl_dbus::Result<ZbusOwnedFd>;
    async fn connect(
        &self,
        proto: u16,
        bdaddr: Vec<u8>,
        bdaddr_type: u8,
        psm: u16,
        cid: u16,
        channel: u8,
        sec_level: u8,
    ) -> asl_dbus::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)>;
    async fn listen(
        &self,
        proto: u16,
        psm: u16,
        cid: u16,
        channel: u8,
        sec_level: u8,
    ) -> asl_dbus::Result<(u64, u16)>;
    async fn close_listener(&self, listener_id: u64) -> asl_dbus::Result<()>;
    async fn accept(&self, token: u64) -> asl_dbus::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)>;
}

/// Thin `zbus` interface adapter delegating to [`BluetoothService`].
/// Also generates [`BluetoothProxy`] and serves as the introspection XML source.
pub struct BluetoothInterface(Option<Arc<dyn BluetoothService>>);

impl BluetoothInterface {
    pub fn new(service: Arc<dyn BluetoothService>) -> Self {
        Self(Some(service))
    }

    pub(crate) fn introspect_stub() -> Self {
        Self(None)
    }

    fn svc(&self) -> &dyn BluetoothService {
        self.0
            .as_deref()
            .expect("BluetoothInterface introspect stub invoked at runtime")
    }
}

#[zbus::interface(
    name = "dev.asl.Bluetooth1",
    proxy(
        default_service = "dev.asl.Bluetooth1",
        default_path = "/dev/asl/Bluetooth",
        async_name = "BluetoothProxy",
    )
)]
impl BluetoothInterface {
    #[zbus(out_args("bdaddr", "flags", "conn_count"))]
    async fn get_adapter_info(&self) -> (Vec<u8>, u16, u16) {
        self.svc().get_adapter_info().await
    }

    #[zbus(out_args("conns"))]
    async fn get_conn_list(&self) -> Vec<(Vec<u8>, u8, u8)> {
        self.svc().get_conn_list().await
    }

    async fn hci_dev_ctl(&self, ctl: u8) -> asl_dbus::Result<()> {
        self.svc().hci_dev_ctl(ctl).await
    }

    #[zbus(out_args("fd"))]
    async fn open_mgmt(&self) -> asl_dbus::Result<ZbusOwnedFd> {
        self.svc().open_mgmt().await
    }

    #[zbus(out_args("fd", "mtu", "peer_bdaddr", "peer_addr_type"))]
    async fn connect(
        &self,
        proto: u16,
        bdaddr: Vec<u8>,
        bdaddr_type: u8,
        psm: u16,
        cid: u16,
        channel: u8,
        sec_level: u8,
    ) -> asl_dbus::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        self.svc()
            .connect(proto, bdaddr, bdaddr_type, psm, cid, channel, sec_level)
            .await
    }

    #[zbus(out_args("listener_id", "assigned_psm"))]
    async fn listen(
        &self,
        proto: u16,
        psm: u16,
        cid: u16,
        channel: u8,
        sec_level: u8,
    ) -> asl_dbus::Result<(u64, u16)> {
        self.svc().listen(proto, psm, cid, channel, sec_level).await
    }

    async fn close_listener(&self, listener_id: u64) -> asl_dbus::Result<()> {
        self.svc().close_listener(listener_id).await
    }

    #[zbus(out_args("fd", "mtu", "peer_bdaddr", "peer_addr_type"))]
    async fn accept(&self, token: u64) -> asl_dbus::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        self.svc().accept(token).await
    }

    #[zbus(signal)]
    pub async fn adapter_changed(
        emitter: &SignalEmitter<'_>,
        bdaddr: Vec<u8>,
        flags: u16,
        conn_count: u16,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn incoming(
        emitter: &SignalEmitter<'_>,
        listener_id: u64,
        token: u64,
        peer_bdaddr: Vec<u8>,
        peer_addr_type: u8,
        mtu: u16,
    ) -> zbus::Result<()>;
}
