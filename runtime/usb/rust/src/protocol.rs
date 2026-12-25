//! Shared USB domain descriptors, leak-safe `NativeUsbFd` owner, and `UsbHost` UniFFI trait.

#[cfg(target_os = "android")]
use std::os::fd::BorrowedFd;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use asl_dbus::{Errno, ErrnoError, errno_with_msg};
use asl_foundation::sync::MutexUnpoisonExt;
#[cfg(target_os = "android")]
use rustix::io::fcntl_dupfd_cloexec;

/// Typed host USB errors mapped to `dev.asl.Error.<ERRNO>` over P2P D-Bus.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(target_os = "android", derive(uniffi::Error))]
pub enum UsbError {
    #[error("usb device not found: {reason}")]
    NoDevice { reason: String },
    #[error("usb permission denied: {reason}")]
    PermissionDenied { reason: String },
    #[error("usb device busy: {reason}")]
    Busy { reason: String },
    #[error("usb I/O error: {reason}")]
    Io { reason: String },
}

impl UsbError {
    pub fn into_dbus_error(self) -> ErrnoError {
        match self {
            Self::NoDevice { reason } => errno_with_msg(Errno::ENODEV, reason),
            Self::PermissionDenied { reason } => errno_with_msg(Errno::EACCES, reason),
            Self::Busy { reason } => errno_with_msg(Errno::EBUSY, reason),
            Self::Io { reason } => errno_with_msg(Errno::EIO, reason),
        }
    }
}

/// Leak-safe Rust-owned duplicate of an Android `UsbDeviceConnection` file descriptor.
///
/// Constructed synchronously via [`NativeUsbFd::from_raw_fd`] inside Kotlin's
/// `try { ... } finally { conn.close() }` block so that even if an async UniFFI
/// `open_device` future is cancelled in flight, Rust `Drop` deterministically closes
/// the duplicated `CLOEXEC` kernel FD.
#[derive(Debug)]
#[cfg_attr(target_os = "android", derive(uniffi::Object))]
pub struct NativeUsbFd {
    fd: Mutex<Option<OwnedFd>>,
}

impl NativeUsbFd {
    pub fn from_owned(fd: OwnedFd) -> Arc<Self> {
        Arc::new(Self {
            fd: Mutex::new(Some(fd)),
        })
    }

    pub fn take_fd(&self) -> Option<OwnedFd> {
        self.fd.lock_unpoison().take()
    }

    #[cfg(target_os = "android")]
    fn dup_raw_fd(raw_fd: i32) -> Result<Arc<Self>, UsbError> {
        if raw_fd < 0 {
            return Err(UsbError::Io {
                reason: format!("negative usb file descriptor {raw_fd}"),
            });
        }
        // SAFETY: `raw_fd >= 0` is verified above and the Kotlin caller holds `UsbDeviceConnection`
        // open for the duration of this synchronous call before closing it in `finally`.
        let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
        let dup = fcntl_dupfd_cloexec(borrowed, 0).map_err(|err| UsbError::Io {
            reason: format!("F_DUPFD_CLOEXEC fd={raw_fd}: {err}"),
        })?;
        Ok(Self::from_owned(dup))
    }
}

#[cfg(target_os = "android")]
#[uniffi::export]
impl NativeUsbFd {
    #[uniffi::constructor]
    pub fn from_raw_fd(raw_fd: i32) -> Result<Arc<Self>, UsbError> {
        Self::dup_raw_fd(raw_fd)
    }
}

/// One USB endpoint descriptor parsed from Android `UsbEndpoint`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeUsbEndpoint {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

/// One USB interface descriptor (including alternate settings) parsed from Android `UsbInterface`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeUsbInterface {
    pub iface_number: u8,
    pub alt_setting: u8,
    pub iface_class: u8,
    pub iface_subclass: u8,
    pub iface_protocol: u8,
    pub iface_name: String,
    pub endpoints: Vec<NativeUsbEndpoint>,
}

/// One USB configuration descriptor parsed from Android `UsbConfiguration`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeUsbConfig {
    pub config_value: u8,
    pub attributes: u8,
    pub max_power_ma: u16,
    pub interfaces: Vec<NativeUsbInterface>,
}

/// Structured Android `UsbDevice` snapshot delivered by Kotlin `UsbDeviceMonitor`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeUsbDeviceSnapshot {
    pub device_id: u32,
    /// Candidate bus number parsed from `/dev/bus/usb/BBB/DDD` (`0` = allocate automatically).
    pub bus_num: u8,
    /// Candidate device address parsed from `/dev/bus/usb/BBB/DDD` (`0` = allocate automatically).
    pub dev_num: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub bcd_usb: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub has_permission: bool,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub configs: Vec<NativeUsbConfig>,
}

/// Result returned by Kotlin `UsbHost.open_device`.
#[derive(Clone, Debug)]
#[cfg_attr(target_os = "android", derive(uniffi::Record))]
pub struct NativeUsbOpenResult {
    pub fd: Arc<NativeUsbFd>,
    pub raw_descriptors: Vec<u8>,
    pub serial: String,
}

/// Async foreign callback trait implemented by Kotlin `UsbSessionHost`.
#[cfg_attr(target_os = "android", uniffi::export(with_foreign))]
#[async_trait::async_trait]
pub trait UsbHost: Send + Sync {
    /// Fired whenever `(active_connections, active_leases)` changes so `UsbRole` updates
    /// `isIdle` and releases its `connectedDevice` foreground-service lease when idle.
    fn on_active_state_changed(&self, active_connections: u32, active_leases: u32);

    /// Opens a fresh `UsbDeviceConnection` for `device_id` (triggering single-flight
    /// `UsbManager.requestPermission` if `request_permission` is true and not yet permitted)
    /// and returns a leak-safe duplicated kernel `usbdevfs` FD plus raw hardware descriptors.
    async fn open_device(
        &self,
        device_id: u32,
        request_permission: bool,
    ) -> Result<NativeUsbOpenResult, UsbError>;
}
