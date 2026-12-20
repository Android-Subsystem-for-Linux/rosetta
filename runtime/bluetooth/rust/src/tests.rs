use std::{
    collections::HashMap,
    io::IoSliceMut,
    os::fd::{AsFd, OwnedFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use rustix::net::{RecvAncillaryBuffer, RecvFlags, SendFlags, recvmsg, send};
use tokio::sync::mpsc;

use crate::{
    ble_ad::parse_ad_data,
    types::{
        BluetoothError, BluetoothHost, NativeAdapterInfo, NativeAdvertiseData,
        NativeAdvertisingParams, NativeGattCharacteristic, NativeGattDatabase,
        NativeGattDescriptor, NativeGattReadResult, NativeGattService, NativeGattSessionInfo,
        NativeStreamHandle, NativeStreamReady, SPP_UUID,
    },
};

pub(crate) struct MockHost {
    pub active_sessions: AtomicU32,
    pub gatt_vals: Mutex<HashMap<u32, Vec<u8>>>,
    pub gatt_op_log: Mutex<Vec<String>>,
    pub adv_seen: Mutex<Option<NativeAdvertiseData>>,
    pub last_session_id: Mutex<String>,
    pub sync_tx: mpsc::UnboundedSender<NativeGattDatabase>,
    pub reply_tx: mpsc::UnboundedSender<(u32, u32, Vec<u8>)>,
    pub release_tx: mpsc::UnboundedSender<String>,
}

#[async_trait::async_trait]
impl BluetoothHost for MockHost {
    fn on_active_sessions_changed(&self, count: u32) {
        self.active_sessions.store(count, Ordering::SeqCst);
    }

    async fn set_discovery(&self, sid: String, _en: bool, _m: u32) -> Result<(), BluetoothError> {
        *self.last_session_id.lock().unwrap() = sid;
        Ok(())
    }

    async fn create_bond(&self, _sid: String, _a: String, _t: u8) -> Result<(), BluetoothError> {
        Ok(())
    }

    async fn fetch_uuids(
        &self,
        _sid: String,
        _a: String,
        _t: u8,
    ) -> Result<Vec<String>, BluetoothError> {
        Ok(vec![SPP_UUID.to_owned()])
    }

    async fn gatt_connect(
        &self,
        sid: String,
        _addr: String,
        _addr_type: u8,
    ) -> Result<NativeGattSessionInfo, BluetoothError> {
        *self.last_session_id.lock().unwrap() = sid;
        Ok(NativeGattSessionInfo {
            conn_id: "conn-1".to_owned(),
            mtu: 247,
            database: NativeGattDatabase {
                services: vec![NativeGattService {
                    start_handle: 0x0010,
                    end_handle: 0x0019,
                    uuid: "0000180f-0000-1000-8000-00805f9b34fb".to_owned(),
                    primary: true,
                    instance_id: 0,
                    characteristics: vec![NativeGattCharacteristic {
                        declaration_handle: 0x0011,
                        value_handle: 0x0015,
                        uuid: "00002a19-0000-1000-8000-00805f9b34fb".to_owned(),
                        properties: 0x1E,
                        permissions: 0,
                        instance_id: 0,
                        descriptors: vec![NativeGattDescriptor {
                            handle: 0x0018,
                            uuid: "00002902-0000-1000-8000-00805f9b34fb".to_owned(),
                            permissions: 0,
                        }],
                    }],
                }],
            },
        })
    }

    fn gatt_disconnect(&self, _sid: String, _cid: String) {}

    async fn gatt_read(&self, _sid: String, _cid: String, handle: u32) -> NativeGattReadResult {
        self.gatt_op_log
            .lock()
            .unwrap()
            .push(format!("read:{handle:#x}"));
        let value = self
            .gatt_vals
            .lock()
            .unwrap()
            .get(&handle)
            .cloned()
            .unwrap_or_default();
        NativeGattReadResult {
            att_status: 0,
            value,
        }
    }

    async fn gatt_write(
        &self,
        _sid: String,
        _cid: String,
        handle: u32,
        value: Vec<u8>,
        without_response: bool,
    ) -> u32 {
        if without_response {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let tag = if without_response { "wcmd" } else { "wreq" };
        self.gatt_op_log
            .lock()
            .unwrap()
            .push(format!("{tag}:{handle:#x}:{value:?}"));
        self.gatt_vals.lock().unwrap().insert(handle, value);
        0
    }

    async fn gatt_set_notify(
        &self,
        _sid: String,
        _cid: String,
        value_handle: u32,
        notify: bool,
        _indicate: bool,
    ) -> u32 {
        self.gatt_op_log
            .lock()
            .unwrap()
            .push(format!("cccd:{value_handle:#x}:{notify}"));
        0
    }

    async fn set_advertising(
        &self,
        _sid: String,
        params: NativeAdvertisingParams,
    ) -> Result<(), BluetoothError> {
        *self.adv_seen.lock().unwrap() = Some(params.adv_data);
        Ok(())
    }

    async fn sync_gatt_server(
        &self,
        _sid: String,
        database: NativeGattDatabase,
    ) -> Result<(), BluetoothError> {
        let _ = self.sync_tx.send(database);
        Ok(())
    }

    fn gatt_server_reply(&self, _sid: String, request_id: u32, att_status: u32, value: Vec<u8>) {
        let _ = self.reply_tx.send((request_id, att_status, value));
    }

    fn gatt_server_notify(&self, _sid: String, _addr: String, _h: u32, _v: Vec<u8>, _ind: bool) {}

    async fn open_stream(
        &self,
        _sid: String,
        _transport: u8,
        address: String,
        _uuid: String,
        _psm: u32,
        _secure: bool,
        stream: Arc<NativeStreamHandle>,
    ) -> Result<NativeStreamReady, BluetoothError> {
        tokio::spawn(async move {
            while let Some(data) = stream.recv().await {
                if !stream.send([b"host:".as_slice(), &data].concat()).await {
                    break;
                }
            }
        });
        Ok(NativeStreamReady {
            mtu: 512,
            peer_address: address,
            peer_address_type: 0,
        })
    }

    async fn listen_stream(
        &self,
        _sid: String,
        _lid: u64,
        _t: u8,
        _u: String,
        _n: String,
        _s: bool,
    ) -> Result<u32, BluetoothError> {
        Ok(0x0081)
    }

    fn close_listener(&self, _sid: String, _lid: u64) {}

    async fn accept_stream(
        &self,
        _sid: String,
        _incoming_id: u64,
        _stream: Arc<NativeStreamHandle>,
    ) -> Result<(), BluetoothError> {
        Ok(())
    }

    fn release_session(&self, session_id: String) {
        let _ = self.release_tx.send(session_id);
    }
}

pub(crate) fn send_pkt(fd: &OwnedFd, data: &[u8]) {
    assert_eq!(
        send(fd.as_fd(), data, SendFlags::NOSIGNAL).expect("send"),
        data.len()
    );
}

pub(crate) fn recv_pkt(fd: &OwnedFd) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let mut iov = [IoSliceMut::new(&mut buf)];
    let mut anc = RecvAncillaryBuffer::default();
    let msg = recvmsg(fd.as_fd(), &mut iov, &mut anc, RecvFlags::empty()).expect("recvmsg");
    buf.truncate(msg.bytes);
    buf
}

pub(crate) async fn recv_pkt_async(fd: Arc<OwnedFd>) -> Vec<u8> {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || recv_pkt(&fd)),
    )
    .await
    .expect("recv_pkt timeout")
    .expect("join")
}

pub(crate) fn mgmt_cmd(opcode: u16, index: u16, params: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + params.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(&(params.len() as u16).to_le_bytes());
    out.extend_from_slice(params);
    out
}

pub(crate) fn temp_sock(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("asl-bt-{label}-{}-{n}.sock", std::process::id()))
}

pub(crate) fn powered_adapter() -> NativeAdapterInfo {
    NativeAdapterInfo {
        address: "11:22:33:44:55:66".to_owned(),
        name: "Pixel BT".to_owned(),
        available: true,
        powered: true,
        permission_granted: true,
        le_supported: true,
        le_peripheral_supported: true,
        discovering: false,
        discoverable: false,
        class_of_device: 0x5A020C,
        bonded_devices: Vec::new(),
    }
}

#[test]
fn ble_ad_parser_extracts_uuids_mfg_and_flags() {
    let raw: &[u8] = &[
        0x03, 0x03, 0x0D, 0x18, // Complete 16-bit UUID 0x180D
        0x05, 0xFF, 0xE0, 0x00, 0xAA, 0xBB, // Manufacturer 0x00E0 -> [AA, BB]
        0x04, 0x09, b'A', b'S', b'L', // Complete Local Name
        0x02, 0x0A, 0xF8, // Tx Power
    ];
    let parsed = parse_ad_data(raw);
    assert_eq!(
        parsed.service_uuids,
        vec!["0000180d-0000-1000-8000-00805f9b34fb"]
    );
    assert_eq!(parsed.manufacturer_data.len(), 1);
    assert_eq!(parsed.manufacturer_data[0].manufacturer_id, 0x00E0);
    assert_eq!(parsed.manufacturer_data[0].data, vec![0xAA, 0xBB]);
    assert!(parsed.include_device_name);
    assert!(parsed.include_tx_power);
}

#[tokio::test(flavor = "current_thread")]
async fn mgmt_channel_isolates_critical_events_from_scan_storm() {
    let (tx, mut rx) = crate::session::mgmt_channel();
    for i in 0..1000u16 {
        tx.send_scan(vec![0x12, 0x00, (i & 0xFF) as u8, (i >> 8) as u8]);
    }
    tx.send_critical(vec![0x01, 0x00, 0xAA]);
    assert_eq!(rx.next_frame().await.unwrap(), vec![0x01, 0x00, 0xAA]);
    drop(tx);
    let mut scans = Vec::new();
    while let Some(f) = rx.next_frame().await {
        scans.push(u16::from_le_bytes([f[2], f[3]]));
    }
    assert_eq!(scans.len(), 128);
    assert_eq!(scans[0], 1000 - 128);
    assert_eq!(*scans.last().unwrap(), 999);
}
