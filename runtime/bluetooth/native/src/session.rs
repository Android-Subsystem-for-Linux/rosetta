//! Per-container Bluetooth session state, isolated MGMT event queues (512 critical /
//! 128 DROP_OLDEST scan), and bidirectional RFCOMM/LE-CoC stream relays.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};

use crate::{
    gatt_client::GattClientBridge,
    gatt_server::GattServerBridge,
    mgmt::{
        MGMT_EV_DEVICE_CONNECTED, MGMT_EV_DEVICE_DISCONNECTED, MGMT_SETTING_ADVERTISING,
        MGMT_SETTING_BONDABLE, MGMT_SETTING_BREDR, MGMT_SETTING_CONNECTABLE,
        MGMT_SETTING_DISCOVERABLE, MGMT_SETTING_LE, MGMT_SETTING_POWERED, MGMT_SETTING_SECURE_CONN,
        MGMT_SETTING_SSP, encode_device_connected, encode_device_disconnected, encode_event,
    },
    sdp::SdpBinding,
    types::{
        ADAPTER_FLAG_AVAILABLE, ADAPTER_FLAG_LE_SUPPORTED, ADAPTER_FLAG_PERMISSION_GRANTED,
        ADAPTER_FLAG_POWERED, ADDR_TYPE_BREDR, DEFAULT_CONTROLLER_ADDR, DEFAULT_CONTROLLER_NAME,
        DEFAULT_SHORT_NAME, NativeAdapterInfo, format_bdaddr, lock_unpoison, parse_bdaddr,
        read_unpoison, write_unpoison,
    },
};

const MGMT_CRITICAL_CAP: usize = 512;
const MGMT_SCAN_CAP: usize = 128;
const STREAM_QUEUE_CAP: usize = 64;

#[derive(Clone)]
pub struct MgmtSender {
    critical_tx: mpsc::Sender<Vec<u8>>,
    scan_queue: Arc<Mutex<VecDeque<Vec<u8>>>>,
    scan_notify: Arc<Notify>,
}

pub struct MgmtReceiver {
    critical_rx: mpsc::Receiver<Vec<u8>>,
    scan_queue: Arc<Mutex<VecDeque<Vec<u8>>>>,
    scan_notify: Arc<Notify>,
}

pub fn mgmt_channel() -> (MgmtSender, MgmtReceiver) {
    let (critical_tx, critical_rx) = mpsc::channel(MGMT_CRITICAL_CAP);
    let scan_queue = Arc::new(Mutex::new(VecDeque::with_capacity(MGMT_SCAN_CAP)));
    let scan_notify = Arc::new(Notify::new());
    (
        MgmtSender {
            critical_tx,
            scan_queue: Arc::clone(&scan_queue),
            scan_notify: Arc::clone(&scan_notify),
        },
        MgmtReceiver {
            critical_rx,
            scan_queue,
            scan_notify,
        },
    )
}

impl MgmtSender {
    pub fn send_critical(&self, frame: Vec<u8>) {
        if self.critical_tx.try_send(frame).is_err() {
            log::warn!("bluetooth: mgmt critical event queue full or closed");
        }
    }

    pub fn send_scan(&self, frame: Vec<u8>) {
        let mut q = lock_unpoison(&self.scan_queue);
        if q.len() >= MGMT_SCAN_CAP {
            q.pop_front();
        }
        q.push_back(frame);
        drop(q);
        self.scan_notify.notify_one();
    }
}

impl MgmtReceiver {
    pub async fn next_frame(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Ok(frame) = self.critical_rx.try_recv() {
                return Some(frame);
            }
            if let Some(frame) = lock_unpoison(&self.scan_queue).pop_front() {
                return Some(frame);
            }
            tokio::select! {
                biased;
                maybe = self.critical_rx.recv() => return maybe,
                () = self.scan_notify.notified() => {}
            }
        }
    }
}

/// Bidirectional async byte-chunk relay between a guest `SOCK_SEQPACKET` FD and a
/// UniFFI `NativeStreamHandle` held by Kotlin's `SocketStreamBridge`.
pub struct StreamRelay {
    to_host_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    to_host_rx: AsyncMutex<mpsc::Receiver<Vec<u8>>>,
    from_host_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    from_host_rx: Mutex<Option<mpsc::Receiver<Vec<u8>>>>,
    closed: AtomicBool,
}

impl StreamRelay {
    pub fn new() -> Arc<Self> {
        let (to_host_tx, to_host_rx) = mpsc::channel(STREAM_QUEUE_CAP);
        let (from_host_tx, from_host_rx) = mpsc::channel(STREAM_QUEUE_CAP);
        Arc::new(Self {
            to_host_tx: Mutex::new(Some(to_host_tx)),
            to_host_rx: AsyncMutex::new(to_host_rx),
            from_host_tx: Mutex::new(Some(from_host_tx)),
            from_host_rx: Mutex::new(Some(from_host_rx)),
            closed: AtomicBool::new(false),
        })
    }

    pub fn take_from_host_rx(&self) -> Option<mpsc::Receiver<Vec<u8>>> {
        lock_unpoison(&self.from_host_rx).take()
    }

    pub async fn push_from_guest(&self, data: Vec<u8>) -> bool {
        let tx = lock_unpoison(&self.to_host_tx).clone();
        match tx {
            Some(tx) => tx.send(data).await.is_ok(),
            None => false,
        }
    }

    pub async fn recv_for_host(&self) -> Option<Vec<u8>> {
        self.to_host_rx.lock().await.recv().await
    }

    pub async fn send_from_host(&self, data: Vec<u8>) -> bool {
        let tx = lock_unpoison(&self.from_host_tx).clone();
        match tx {
            Some(tx) => tx.send(data).await.is_ok(),
            None => false,
        }
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            lock_unpoison(&self.to_host_tx).take();
            lock_unpoison(&self.from_host_tx).take();
        }
    }
}

/// Shared host adapter state updated from Kotlin `AdapterMonitor`.
pub struct AdapterState {
    info: RwLock<NativeAdapterInfo>,
}

impl AdapterState {
    pub fn new(initial: NativeAdapterInfo) -> Self {
        Self {
            info: RwLock::new(initial),
        }
    }

    pub fn get(&self) -> NativeAdapterInfo {
        read_unpoison(&self.info).clone()
    }

    pub fn update(&self, info: NativeAdapterInfo) {
        *write_unpoison(&self.info) = info;
    }

    pub fn controller_bdaddr(&self) -> [u8; 6] {
        parse_bdaddr(&read_unpoison(&self.info).address)
            .filter(|&a| a != [0; 6])
            .unwrap_or(DEFAULT_CONTROLLER_ADDR)
    }

    pub fn snapshot(&self, conn_count: u16) -> (Vec<u8>, u16, u16) {
        let info = self.get();
        let mut flags = 0u16;
        if info.available {
            flags |= ADAPTER_FLAG_AVAILABLE;
        }
        if info.powered {
            flags |= ADAPTER_FLAG_POWERED;
        }
        if info.permission_granted {
            flags |= ADAPTER_FLAG_PERMISSION_GRANTED;
        }
        if info.le_supported {
            flags |= ADAPTER_FLAG_LE_SUPPORTED;
        }
        (self.controller_bdaddr().to_vec(), flags, conn_count)
    }
}

#[derive(Clone, Copy)]
pub struct ConnEntry {
    pub bdaddr: [u8; 6],
    pub addr_type: u8,
    pub link_type: u8,
}

pub struct SessionInner {
    pub local_name: String,
    pub local_short_name: String,
    pub appearance: u16,
    pub dev_class: [u8; 3],
    pub uuids: HashMap<[u8; 16], u8>,
    pub adv_instances: HashSet<u8>,
    pub discovering: bool,
    pub discovery_mask: u8,
    pub mgmt_senders: HashMap<u64, MgmtSender>,
    pub active_conns: HashMap<String, ConnEntry>,
    pub sdp_channels: HashMap<(String, u8), String>,
    pub gatt_servers: HashMap<String, Arc<GattServerBridge>>,
    pub gatt_client: Option<Arc<GattClientBridge>>,
    pub local_att_listener_id: Option<u64>,
    pub local_att_probing: bool,
    pub listener_ids: HashSet<u64>,
    pub active_relays: HashMap<u64, Arc<StreamRelay>>,
}

pub enum BtSignal {
    AdapterChanged {
        bdaddr: Vec<u8>,
        flags: u16,
        conn_count: u16,
    },
    Incoming {
        listener_id: u64,
        token: u64,
        peer_bdaddr: Vec<u8>,
        peer_addr_type: u8,
        mtu: u16,
    },
}

pub struct SessionState {
    pub id: String,
    signal_tx: mpsc::UnboundedSender<BtSignal>,
    pub inner: Mutex<SessionInner>,
}

impl SessionState {
    pub fn new(
        id: String,
        adapter: &NativeAdapterInfo,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<BtSignal>) {
        let name = if adapter.name.is_empty() {
            DEFAULT_CONTROLLER_NAME.to_owned()
        } else {
            adapter.name.clone()
        };
        let c = adapter.class_of_device;
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                id,
                signal_tx,
                inner: Mutex::new(SessionInner {
                    local_name: name,
                    local_short_name: DEFAULT_SHORT_NAME.to_owned(),
                    appearance: 0,
                    dev_class: [c as u8, (c >> 8) as u8, (c >> 16) as u8],
                    uuids: HashMap::new(),
                    adv_instances: HashSet::new(),
                    discovering: false,
                    discovery_mask: 0,
                    mgmt_senders: HashMap::new(),
                    active_conns: HashMap::new(),
                    sdp_channels: HashMap::new(),
                    gatt_servers: HashMap::new(),
                    gatt_client: None,
                    local_att_listener_id: None,
                    local_att_probing: false,
                    listener_ids: HashSet::new(),
                    active_relays: HashMap::new(),
                }),
            }),
            signal_rx,
        )
    }

    pub fn send_signal(&self, sig: BtSignal) -> bool {
        self.signal_tx.send(sig).is_ok()
    }

    pub fn supported_settings(adapter: &NativeAdapterInfo) -> u32 {
        let mut s = MGMT_SETTING_POWERED
            | MGMT_SETTING_CONNECTABLE
            | MGMT_SETTING_BONDABLE
            | MGMT_SETTING_SSP
            | MGMT_SETTING_BREDR
            | MGMT_SETTING_LE
            | MGMT_SETTING_SECURE_CONN;
        if adapter.le_peripheral_supported {
            s |= MGMT_SETTING_ADVERTISING;
        }
        s
    }

    pub fn current_settings_locked(inner: &SessionInner, adapter: &NativeAdapterInfo) -> u32 {
        if !(adapter.powered && adapter.permission_granted) {
            return 0;
        }
        let mut s = MGMT_SETTING_POWERED
            | MGMT_SETTING_CONNECTABLE
            | MGMT_SETTING_BONDABLE
            | MGMT_SETTING_SSP
            | MGMT_SETTING_BREDR;
        if adapter.le_supported {
            s |= MGMT_SETTING_LE | MGMT_SETTING_SECURE_CONN;
        }
        if adapter.discoverable {
            s |= MGMT_SETTING_DISCOVERABLE;
        }
        if !inner.adv_instances.is_empty() {
            s |= MGMT_SETTING_ADVERTISING;
        }
        s
    }

    pub fn broadcast_mgmt_critical(&self, event_code: u16, payload: &[u8]) {
        let frame = encode_event(event_code, 0, payload);
        let senders: Vec<MgmtSender> = lock_unpoison(&self.inner)
            .mgmt_senders
            .values()
            .cloned()
            .collect();
        for tx in senders {
            tx.send_critical(frame.clone());
        }
    }

    pub fn broadcast_mgmt_scan(&self, event_code: u16, payload: &[u8]) {
        let frame = encode_event(event_code, 0, payload);
        let senders: Vec<MgmtSender> = lock_unpoison(&self.inner)
            .mgmt_senders
            .values()
            .cloned()
            .collect();
        for tx in senders {
            tx.send_scan(frame.clone());
        }
    }

    pub fn record_connection(&self, bdaddr: [u8; 6], addr_type: u8, connected: bool) {
        let key = format_bdaddr(bdaddr);
        {
            let mut st = lock_unpoison(&self.inner);
            if connected {
                st.active_conns.insert(
                    key,
                    ConnEntry {
                        bdaddr,
                        addr_type,
                        link_type: u8::from(addr_type != ADDR_TYPE_BREDR),
                    },
                );
            } else {
                st.active_conns.remove(&key);
            }
        }
        if connected {
            self.broadcast_mgmt_critical(
                MGMT_EV_DEVICE_CONNECTED,
                &encode_device_connected(bdaddr, addr_type),
            );
        } else {
            self.broadcast_mgmt_critical(
                MGMT_EV_DEVICE_DISCONNECTED,
                &encode_device_disconnected(bdaddr, addr_type),
            );
        }
    }

    pub fn register_sdp_channels(&self, addr: &str, uuids: &[String]) -> Vec<SdpBinding> {
        let norm = addr.to_ascii_uppercase();
        let mut st = lock_unpoison(&self.inner);
        let mut bindings = Vec::with_capacity(uuids.len());
        let mut ch = 1u8;
        for raw in uuids {
            let Ok(parsed) = uuid::Uuid::parse_str(raw.trim()) else {
                continue;
            };
            if ch > 30 {
                break;
            }
            let u = parsed.hyphenated().to_string();
            st.sdp_channels.insert((norm.clone(), ch), u.clone());
            bindings.push(SdpBinding {
                uuid: u,
                channel: ch,
            });
            ch += 1;
        }
        bindings
    }

    pub fn lookup_sdp_uuid(&self, addr: &str, channel: u8) -> Option<String> {
        lock_unpoison(&self.inner)
            .sdp_channels
            .get(&(addr.to_ascii_uppercase(), channel))
            .cloned()
    }

    pub fn active_conns_snapshot(&self) -> Vec<ConnEntry> {
        lock_unpoison(&self.inner)
            .active_conns
            .values()
            .copied()
            .collect()
    }

    /// Tears down all session-owned BlueZ bridges, relays, and listeners, returning listener IDs.
    pub fn teardown(&self) -> Vec<u64> {
        let (gatts, client, listeners, relays) = {
            let mut st = lock_unpoison(&self.inner);
            let gatts: Vec<Arc<GattServerBridge>> =
                st.gatt_servers.drain().map(|(_, v)| v).collect();
            let client = st.gatt_client.take();
            let listeners: Vec<u64> = st.listener_ids.drain().collect();
            let relays: Vec<Arc<StreamRelay>> = st.active_relays.drain().map(|(_, v)| v).collect();
            st.local_att_listener_id = None;
            st.local_att_probing = false;
            st.mgmt_senders.clear();
            st.active_conns.clear();
            (gatts, client, listeners, relays)
        };
        for g in gatts {
            g.close(false);
        }
        if let Some(c) = client {
            c.close();
        }
        for r in relays {
            r.close();
        }
        listeners
    }
}
