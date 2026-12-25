//! Canonical `dev.asl.Usb1` P2P D-Bus contract between Sentry `/dev/bus/usb/*`
//! virtual USB host controller and host `UsbRole`.

use serde::{Deserialize, Serialize};
use zbus::{OwnedFd as ZbusOwnedFd, object_server::SignalEmitter, zvariant::Type};

pub const USB_OBJECT_PATH: &str = "/dev/asl/Usb";
pub const USB_INTERFACE_NAME: &str = "dev.asl.Usb1";

/// Linux `enum usb_device_speed` wire values (`include/uapi/linux/usb/ch9.h`).
pub const USB_SPEED_UNKNOWN: u8 = 0;
pub const USB_SPEED_LOW: u8 = 1;
pub const USB_SPEED_FULL: u8 = 2;
pub const USB_SPEED_HIGH: u8 = 3;
pub const USB_SPEED_SUPER: u8 = 5;
pub const USB_SPEED_SUPER_PLUS: u8 = 6;

/// Active-configuration interface summary exposed in sysfs (`<dev>:<cfg>.<iface>`)
/// and udev `ID_USB_INTERFACES`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UsbInterfaceWire {
    pub config_value: u8,
    pub iface_number: u8,
    pub alt_setting: u8,
    pub iface_class: u8,
    pub iface_subclass: u8,
    pub iface_protocol: u8,
    pub num_endpoints: u8,
    pub iface_name: String,
}

/// Complete host metadata snapshot for one attached Android USB device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UsbDeviceWire {
    pub device_id: u32,
    pub bus_num: u8,
    pub dev_num: u8,
    pub port_num: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub bcd_usb: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub max_packet_size0: u8,
    pub num_configurations: u8,
    pub active_config: u8,
    pub speed_code: u8,
    pub has_permission: bool,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub raw_descriptors: Vec<u8>,
    pub interfaces: Vec<UsbInterfaceWire>,
}

#[async_trait::async_trait]
pub trait UsbService: Send + Sync + 'static {
    async fn list_devices(&self) -> crate::Result<Vec<UsbDeviceWire>>;

    async fn open_device(
        &self,
        device_id: u32,
        request_permission: bool,
    ) -> crate::Result<(u64, UsbDeviceWire, ZbusOwnedFd)>;

    async fn close_device(&self, lease_id: u64) -> crate::Result<()>;
}

crate::define_service_interface!(
    /// Thin `zbus` interface adapter delegating to [`UsbService`].
    /// Also generates [`UsbProxy`] and exports introspection XML for `dbus-codegen-go`.
    UsbInterface => UsbService
);

#[zbus::interface(
    name = "dev.asl.Usb1",
    proxy(
        default_service = "dev.asl.Usb1",
        default_path = "/dev/asl/Usb",
        async_name = "UsbProxy",
    )
)]
impl UsbInterface {
    #[zbus(out_args("devices"))]
    async fn list_devices(&self) -> crate::Result<Vec<UsbDeviceWire>> {
        self.svc().list_devices().await
    }

    #[zbus(out_args("lease_id", "device", "fd"))]
    async fn open_device(
        &self,
        device_id: u32,
        request_permission: bool,
    ) -> crate::Result<(u64, UsbDeviceWire, ZbusOwnedFd)> {
        self.svc().open_device(device_id, request_permission).await
    }

    async fn close_device(&self, lease_id: u64) -> crate::Result<()> {
        self.svc().close_device(lease_id).await
    }

    #[zbus(signal)]
    pub async fn device_added(
        emitter: &SignalEmitter<'_>,
        device: UsbDeviceWire,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn device_updated(
        emitter: &SignalEmitter<'_>,
        device: UsbDeviceWire,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn device_removed(emitter: &SignalEmitter<'_>, device_id: u32) -> zbus::Result<()>;
}
