use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

use asl_dbus_contracts::usb::{USB_SPEED_HIGH, USB_SPEED_SUPER, USB_SPEED_SUPER_PLUS};
use asl_foundation::sync::MutexUnpoisonExt;

use crate::descriptors::{
    extract_active_interfaces, infer_speed_from_bcd_usb, parse_raw_descriptors,
    synthesize_raw_descriptors,
};
use crate::protocol::{
    NativeUsbConfig, NativeUsbDeviceSnapshot, NativeUsbEndpoint, NativeUsbFd, NativeUsbInterface,
    NativeUsbOpenResult, UsbError, UsbHost,
};
use crate::server::UsbServer;
use crate::state::{ActiveCounts, UsbEvent, UsbRegistry};

fn sample_snapshot(device_id: u32, bus_num: u8, dev_num: u8) -> NativeUsbDeviceSnapshot {
    NativeUsbDeviceSnapshot {
        device_id,
        bus_num,
        dev_num,
        vendor_id: 0x18d1,
        product_id: 0x4ee7,
        bcd_device: 0x0400,
        bcd_usb: 0x0200,
        device_class: 0x00,
        device_subclass: 0x00,
        device_protocol: 0x00,
        has_permission: false,
        manufacturer: "Google".to_owned(),
        product: "Pixel".to_owned(),
        serial: String::new(),
        configs: vec![NativeUsbConfig {
            config_value: 1,
            attributes: 0x80,
            max_power_ma: 500,
            interfaces: vec![
                NativeUsbInterface {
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
                },
                NativeUsbInterface {
                    iface_number: 0,
                    alt_setting: 1,
                    iface_class: 0xff,
                    iface_subclass: 0x42,
                    iface_protocol: 0x01,
                    iface_name: "ADB alt1".to_owned(),
                    endpoints: vec![],
                },
            ],
        }],
    }
}

#[test]
fn synthesize_and_parse_descriptors_roundtrip() {
    let snap = sample_snapshot(1, 1, 2);
    let raw = synthesize_raw_descriptors(&snap);
    // 18B device + 9B config + 9B iface0/alt0 + 2*7B eps + 9B iface0/alt1 = 59 bytes.
    assert_eq!(raw.len(), 59);
    let parsed = parse_raw_descriptors(&raw).expect("valid synthesized descriptor");
    assert_eq!(parsed.bcd_usb, 0x0200);
    assert_eq!(parsed.vendor_id, 0x18d1);
    assert_eq!(parsed.product_id, 0x4ee7);
    assert_eq!(parsed.bcd_device, 0x0400);
    assert_eq!(parsed.max_packet_size0, 64);
    assert_eq!(parsed.num_configurations, 1);
    assert_eq!(parsed.first_config_value, 1);

    // wTotalLength for config descriptor = 9 + 9 + 14 + 9 = 41.
    let total_len = u16::from_le_bytes([raw[20], raw[21]]);
    assert_eq!(total_len, 41);
    // bNumInterfaces counts unique interface numbers (1), not alternate settings (2).
    assert_eq!(raw[22], 1);

    let ifaces = extract_active_interfaces(&snap, 1);
    assert_eq!(ifaces.len(), 1);
    assert_eq!(ifaces[0].alt_setting, 0);
    assert_eq!(ifaces[0].num_endpoints, 2);
}

#[test]
fn parse_rejects_truncated_or_wrong_type() {
    assert!(parse_raw_descriptors(&[]).is_none());
    assert!(parse_raw_descriptors(&[18u8; 17]).is_none());
    let mut bad = [0u8; 18];
    bad[0] = 18;
    bad[1] = 0x02; // config instead of device
    assert!(parse_raw_descriptors(&bad).is_none());
}

#[test]
fn speed_inference_covers_usb2_and_usb3() {
    assert_eq!(infer_speed_from_bcd_usb(0x0200), USB_SPEED_HIGH);
    assert_eq!(infer_speed_from_bcd_usb(0x0300), USB_SPEED_SUPER);
    assert_eq!(infer_speed_from_bcd_usb(0x0320), USB_SPEED_SUPER_PLUS);
}

#[test]
fn registry_deduplicates_bus_dev_and_avoids_root_hub_devnum_1() {
    let mut reg = UsbRegistry::new();
    // Preferred devnum=1 (root hub) must be remapped to devnum>=2.
    let Some(UsbEvent::Added(a)) = reg.upsert_device(sample_snapshot(10, 1, 1)) else {
        panic!("expected Added");
    };
    assert_eq!(a.bus_num, 1);
    assert_eq!(a.dev_num, 2);
    assert_eq!(a.port_num, 1);

    // Colliding (1, 2) must receive a distinct dev_num and port_num.
    let Some(UsbEvent::Added(b)) = reg.upsert_device(sample_snapshot(11, 1, 2)) else {
        panic!("expected Added");
    };
    assert_eq!(b.bus_num, 1);
    assert_eq!(b.dev_num, 3);
    assert_eq!(b.port_num, 2);

    // Removing device 10 frees (1, 2) and port 1 for reuse.
    assert!(matches!(reg.remove_device(10), Some(UsbEvent::Removed(10))));
    let Some(UsbEvent::Added(c)) = reg.upsert_device(sample_snapshot(12, 1, 2)) else {
        panic!("expected Added");
    };
    assert_eq!(c.dev_num, 2);
    assert_eq!(c.port_num, 1);
}

#[test]
fn registry_disconnect_releases_only_that_clients_leases() {
    let mut reg = UsbRegistry::new();
    assert_eq!(
        reg.on_client_connected(1),
        ActiveCounts {
            connections: 1,
            leases: 0
        }
    );
    assert_eq!(
        reg.on_client_connected(2),
        ActiveCounts {
            connections: 2,
            leases: 0
        }
    );
    let (l1, c1) = reg.register_lease(1);
    let (l2, c2) = reg.register_lease(2);
    assert_ne!(l1, l2);
    assert_eq!(c1.leases, 1);
    assert_eq!(c2.leases, 2);

    // Client 1 cannot release client 2's lease.
    assert_eq!(reg.release_lease(1, l2).leases, 2);
    // Disconnecting client 1 releases l1 but keeps l2 intact.
    assert_eq!(
        reg.on_client_disconnected(1),
        ActiveCounts {
            connections: 1,
            leases: 1
        }
    );
    assert_eq!(
        reg.release_lease(2, l2),
        ActiveCounts {
            connections: 1,
            leases: 0
        }
    );
}

struct TestHost {
    conns: AtomicU32,
    leases: AtomicU32,
    deny: Mutex<bool>,
}

impl TestHost {
    fn new() -> Self {
        Self {
            conns: AtomicU32::new(0),
            leases: AtomicU32::new(0),
            deny: Mutex::new(false),
        }
    }
}

#[async_trait::async_trait]
impl UsbHost for TestHost {
    fn on_active_state_changed(&self, active_connections: u32, active_leases: u32) {
        self.conns.store(active_connections, Ordering::SeqCst);
        self.leases.store(active_leases, Ordering::SeqCst);
    }

    async fn open_device(
        &self,
        _device_id: u32,
        _request_permission: bool,
    ) -> Result<NativeUsbOpenResult, UsbError> {
        if *self.deny.lock_unpoison() {
            return Err(UsbError::PermissionDenied {
                reason: "denied".to_owned(),
            });
        }
        let (r, _w) = std::os::unix::net::UnixStream::pair().map_err(|err| UsbError::Io {
            reason: err.to_string(),
        })?;
        let mut snap = sample_snapshot(100, 1, 2);
        snap.bcd_device = 0x0555;
        snap.serial = "REAL-SN".to_owned();
        Ok(NativeUsbOpenResult {
            fd: NativeUsbFd::from_owned(r.into()),
            raw_descriptors: synthesize_raw_descriptors(&snap),
            serial: "REAL-SN".to_owned(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2p_dbus_list_open_close_and_hotplug() {
    let dir = std::env::temp_dir().join(format!(
        "asl-usb-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let sock = dir.join("usb.sock");

    let host = Arc::new(TestHost::new());
    let server = UsbServer::start_on(
        sock.clone(),
        vec![sample_snapshot(100, 1, 2)],
        Arc::clone(&host) as Arc<dyn UsbHost>,
        &tokio::runtime::Handle::current(),
    )
    .expect("start server");

    let stream = std::os::unix::net::UnixStream::connect(&sock).expect("connect unix");
    let conn = zbus::connection::Builder::unix_stream(stream)
        .p2p()
        .build()
        .await
        .expect("connect");

    let proxy = asl_dbus_contracts::usb::UsbProxy::new(&conn)
        .await
        .expect("proxy");
    let devices = proxy.list_devices().await.expect("list");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].device_id, 100);
    assert_eq!(devices[0].serial, "");

    let (lease_id, updated, fd) = proxy.open_device(100, true).await.expect("open");
    assert!(lease_id > 0);
    assert_eq!(updated.serial, "REAL-SN");
    assert_eq!(updated.bcd_device, 0x0555);
    drop(fd);
    assert_eq!(server.active_counts().leases, 1);

    proxy.close_device(lease_id).await.expect("close");
    assert_eq!(server.active_counts().leases, 0);

    // Hotplug add + remove reflected in list_devices.
    server.on_device_attached(sample_snapshot(200, 1, 3));
    assert_eq!(proxy.list_devices().await.expect("list2").len(), 2);
    server.on_device_detached(200);
    assert_eq!(proxy.list_devices().await.expect("list3").len(), 1);

    drop(proxy);
    drop(conn);
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

struct BlockingOpenHost {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl UsbHost for BlockingOpenHost {
    fn on_active_state_changed(&self, _active_connections: u32, _active_leases: u32) {}

    async fn open_device(
        &self,
        _device_id: u32,
        _request_permission: bool,
    ) -> Result<NativeUsbOpenResult, UsbError> {
        self.entered.notify_one();
        self.release.notified().await;
        let (r, _w) = std::os::unix::net::UnixStream::pair().map_err(|err| UsbError::Io {
            reason: err.to_string(),
        })?;
        Ok(NativeUsbOpenResult {
            fd: NativeUsbFd::from_owned(r.into()),
            raw_descriptors: Vec::new(),
            serial: String::new(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_during_pending_open_never_leaks_lease() {
    let dir = std::env::temp_dir().join(format!(
        "asl-usb-disc-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let sock = dir.join("usb.sock");

    let host = Arc::new(BlockingOpenHost {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let server = UsbServer::start_on(
        sock.clone(),
        vec![sample_snapshot(100, 1, 2)],
        Arc::clone(&host) as Arc<dyn UsbHost>,
        &tokio::runtime::Handle::current(),
    )
    .expect("start server");

    let stream = std::os::unix::net::UnixStream::connect(&sock).expect("connect unix");
    let conn = zbus::connection::Builder::unix_stream(stream)
        .p2p()
        .build()
        .await
        .expect("connect");
    let proxy = asl_dbus_contracts::usb::UsbProxy::new(&conn)
        .await
        .expect("proxy");

    let open_task = tokio::spawn(async move { proxy.open_device(100, true).await });
    host.entered.notified().await;

    // Disconnect peer while host.open_device is still awaiting user permission.
    let _ = conn.close().await;

    // Wait for server disconnect handler to observe 0 connections.
    for _ in 0..50 {
        if server.active_counts().connections == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(server.active_counts().connections, 0);

    // Release the blocked open_device call; server must NOT register an orphan lease.
    host.release.notify_one();
    let _ = open_task.await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(server.active_counts().leases, 0);
    assert_eq!(server.active_counts().connections, 0);

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
