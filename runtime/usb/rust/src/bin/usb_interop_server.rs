//! Linux host interop helper binary driving a real `UsbServer` over P2P D-Bus
//! for `//tests/interop:interop_test` (Go Sentry `extensions/usb` <-> Rust `asl_usb`).
//!
//! Reads simple newline-delimited commands on stdin (`ATTACH <id>`, `DETACH <id>`, `QUIT`)
//! and serves real `memfd` descriptors in `OpenDevice` so Go Sentry verifies `SCM_RIGHTS`,
//! hotplug signals, `/dev/bus/usb`, `/sys/bus/usb`, `/run/udev`, and netlink uevents.

use std::env;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use asl_usb::protocol::{
    NativeUsbConfig, NativeUsbDeviceSnapshot, NativeUsbEndpoint, NativeUsbFd, NativeUsbInterface,
    NativeUsbOpenResult, UsbError, UsbHost,
};
use asl_usb::server::UsbServer;
use rustix::fs::{MemfdFlags, memfd_create};

struct MockUsbHost;

fn sample_device(device_id: u32, bus_num: u8, dev_num: u8) -> NativeUsbDeviceSnapshot {
    NativeUsbDeviceSnapshot {
        device_id,
        bus_num,
        dev_num,
        vendor_id: 0x0483,
        product_id: 0x3748 + (device_id as u16 & 0x0f),
        bcd_device: 0x0100,
        bcd_usb: 0x0200,
        device_class: 0x00,
        device_subclass: 0x00,
        device_protocol: 0x00,
        has_permission: false,
        manufacturer: "ASL Interop".to_owned(),
        product: format!("Virtual USB Probe {device_id}"),
        serial: String::new(),
        configs: vec![NativeUsbConfig {
            config_value: 1,
            attributes: 0x80,
            max_power_ma: 100,
            interfaces: vec![NativeUsbInterface {
                iface_number: 0,
                alt_setting: 0,
                iface_class: 0xff,
                iface_subclass: 0x42,
                iface_protocol: 0x01,
                iface_name: "ADB".to_owned(),
                endpoints: vec![
                    NativeUsbEndpoint {
                        address: 0x81,
                        attributes: 0x02,
                        max_packet_size: 512,
                        interval: 0,
                    },
                    NativeUsbEndpoint {
                        address: 0x01,
                        attributes: 0x02,
                        max_packet_size: 512,
                        interval: 0,
                    },
                ],
            }],
        }],
    }
}

fn hardware_raw_descriptors(device_id: u32) -> Vec<u8> {
    let mut snap = sample_device(device_id, 1, 2);
    snap.bcd_device = 0x0205;
    snap.serial = format!("SN-{device_id:04}");
    asl_usb::descriptors::synthesize_raw_descriptors(&snap)
}

#[async_trait::async_trait]
impl UsbHost for MockUsbHost {
    fn on_active_state_changed(&self, _active_connections: u32, _active_leases: u32) {}

    async fn open_device(
        &self,
        device_id: u32,
        request_permission: bool,
    ) -> Result<NativeUsbOpenResult, UsbError> {
        if device_id == 999 {
            return Err(UsbError::PermissionDenied {
                reason: "mock denied".to_owned(),
            });
        }
        if !request_permission {
            return Err(UsbError::PermissionDenied {
                reason: "permission not granted".to_owned(),
            });
        }
        let fd =
            memfd_create(c"asl-usb-interop", MemfdFlags::CLOEXEC).map_err(|err| UsbError::Io {
                reason: format!("memfd_create: {err}"),
            })?;
        Ok(NativeUsbOpenResult {
            fd: NativeUsbFd::from_owned(fd),
            raw_descriptors: hardware_raw_descriptors(device_id),
            serial: format!("SN-{device_id:04}"),
        })
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = env::args().skip(1);
    let socket_path = args
        .next()
        .expect("usage: usb_interop_server <socket_path>");
    let initial = vec![sample_device(1001, 1, 2)];
    let server = Arc::new(
        UsbServer::start_on(
            PathBuf::from(socket_path),
            initial,
            Arc::new(MockUsbHost),
            &tokio::runtime::Handle::current(),
        )
        .expect("start usb interop server"),
    );

    println!("READY");
    let _ = io::stdout().flush();

    let srv_cmd = Arc::clone(&server);
    let _ = tokio::task::spawn_blocking(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("ATTACH") => {
                    if let (Some(id), Some(bus), Some(dev)) = (
                        parts.next().and_then(|s| s.parse::<u32>().ok()),
                        parts.next().and_then(|s| s.parse::<u8>().ok()),
                        parts.next().and_then(|s| s.parse::<u8>().ok()),
                    ) {
                        srv_cmd.on_device_attached(sample_device(id, bus, dev));
                        println!("OK");
                        let _ = io::stdout().flush();
                    }
                }
                Some("DETACH") => {
                    if let Some(id) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
                        srv_cmd.on_device_detached(id);
                        println!("OK");
                        let _ = io::stdout().flush();
                    }
                }
                Some("QUIT") => break,
                _ => {}
            }
        }
    })
    .await;

    server.shutdown().await;
}
