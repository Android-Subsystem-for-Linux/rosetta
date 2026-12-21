//! Host Bluetooth P2P D-Bus server owning `asl-bt-reactor`, per-container `SessionState`s,
//! listener/pending-accept tables, and UniFFI event fanout.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use asl_bluez::{BluezReactor, ReactorPoster};
use asl_dbus::{AuthMode, ClientHandler, P2pDbusServer};
use tokio::{runtime::Handle, sync::watch};
use zbus::{Connection, object_server::SignalEmitter};

use crate::{
    dbus_iface::{BluetoothInterface, BtSession, DBUS_OBJECT_PATH},
    mgmt::{
        MGMT_DEV_FOUND_NOT_CONNECTABLE, MGMT_EV_DEVICE_FOUND, MGMT_EV_DEVICE_UNPAIRED,
        MGMT_EV_DISCOVERING, MGMT_EV_NEW_SETTINGS, encode_addr, encode_device_found,
    },
    session::{AdapterState, BtSignal, SessionState},
    types::{
        ADDR_TYPE_LE_PUBLIC, BluetoothHost, DEFAULT_CONTROLLER_NAME, NativeAdapterInfo,
        NativeDeviceFound, NativeGattServerRequest, lock_unpoison, parse_bdaddr, read_unpoison,
        write_unpoison,
    },
};

pub(crate) struct ListenerEntry {
    pub session_id: String,
    pub is_local_att: bool,
}

pub(crate) enum PendingAccept {
    LocalAttProbe {
        session_id: String,
    },
    HostStream {
        session_id: String,
        incoming_id: u64,
        mtu: u16,
        peer_bdaddr: [u8; 6],
        peer_addr_type: u8,
    },
}

pub struct BluetoothServer {
    host: Arc<dyn BluetoothHost>,
    adapter: Arc<AdapterState>,
    poster: ReactorPoster,
    reactor: Mutex<Option<BluezReactor>>,
    rt: Handle,
    dbus_server: Mutex<Option<P2pDbusServer>>,

    next_id: AtomicU64,
    sessions: RwLock<HashMap<String, Arc<SessionState>>>,
    pub(crate) listeners: Mutex<HashMap<u64, ListenerEntry>>,
    pub(crate) pending_accepts: Mutex<HashMap<u64, PendingAccept>>,
}

impl BluetoothServer {
    pub fn start(
        socket_path: PathBuf,
        initial_adapter: NativeAdapterInfo,
        host: Arc<dyn BluetoothHost>,
        rt: &Handle,
    ) -> Result<Arc<Self>, String> {
        let (reactor, poster) =
            BluezReactor::start().map_err(|e| format!("start bluez reactor: {e}"))?;

        let srv = Arc::new(Self {
            host,
            adapter: Arc::new(AdapterState::new(initial_adapter)),
            poster,
            reactor: Mutex::new(Some(reactor)),
            rt: rt.clone(),
            dbus_server: Mutex::new(None),
            next_id: AtomicU64::new(1),
            sessions: RwLock::new(HashMap::new()),
            listeners: Mutex::new(HashMap::new()),
            pending_accepts: Mutex::new(HashMap::new()),
        });

        let display_path = socket_path.display().to_string();
        let dbus_srv = P2pDbusServer::start(
            socket_path,
            AuthMode::External,
            DBUS_OBJECT_PATH,
            rt,
            Arc::new(BtClientHandler(Arc::clone(&srv))),
        )
        .map_err(|e| format!("start p2p dbus {display_path}: {e}"))?;
        *lock_unpoison(&srv.dbus_server) = Some(dbus_srv);
        Ok(srv)
    }

    pub fn host(&self) -> &Arc<dyn BluetoothHost> {
        &self.host
    }

    pub fn poster(&self) -> &ReactorPoster {
        &self.poster
    }

    pub fn rt(&self) -> &Handle {
        &self.rt
    }

    pub fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn adapter_info(&self) -> NativeAdapterInfo {
        self.adapter.get()
    }

    pub fn adapter_state(&self) -> &Arc<AdapterState> {
        &self.adapter
    }

    pub fn controller_bdaddr(&self) -> [u8; 6] {
        self.adapter.controller_bdaddr()
    }

    pub fn active_session_count(&self) -> u32 {
        read_unpoison(&self.sessions).len() as u32
    }

    pub(crate) fn register_session(&self, session: Arc<SessionState>) {
        let count = {
            let mut map = write_unpoison(&self.sessions);
            map.insert(session.id.clone(), session);
            map.len() as u32
        };
        self.host.on_active_sessions_changed(count);
    }

    pub(crate) fn unregister_session(&self, id: &str) {
        let (removed, count) = {
            let mut map = write_unpoison(&self.sessions);
            (map.remove(id), map.len() as u32)
        };
        if let Some(session) = removed {
            let listener_ids = session.teardown();
            {
                let mut ls = lock_unpoison(&self.listeners);
                for lid in listener_ids {
                    ls.remove(&lid);
                }
            }
            lock_unpoison(&self.pending_accepts).retain(|_, entry| match entry {
                PendingAccept::LocalAttProbe { session_id }
                | PendingAccept::HostStream { session_id, .. } => session_id != id,
            });
            self.host.release_session(session.id.clone());
            self.host.on_active_sessions_changed(count);
        }
    }

    pub(crate) fn remove_listener(
        &self,
        session: &SessionState,
        listener_id: u64,
    ) -> Result<(), asl_dbus::Errno> {
        let is_local_att = {
            let mut ls = lock_unpoison(&self.listeners);
            let Some(entry) = ls.get(&listener_id) else {
                return Err(asl_dbus::Errno::ENOENT);
            };
            if entry.session_id != session.id {
                return Err(asl_dbus::Errno::EACCES);
            }
            ls.remove(&listener_id)
                .expect("listener verified present")
                .is_local_att
        };
        let mut st = lock_unpoison(&session.inner);
        st.listener_ids.remove(&listener_id);
        if is_local_att {
            if st.local_att_listener_id == Some(listener_id) {
                st.local_att_listener_id = None;
            }
            st.local_att_probing = false;
            let client = st.gatt_client.take();
            drop(st);
            if let Some(c) = client {
                c.close();
            }
        } else {
            drop(st);
            self.host.close_listener(session.id.clone(), listener_id);
        }
        Ok(())
    }

    fn get_session(&self, session_id: &str) -> Option<Arc<SessionState>> {
        read_unpoison(&self.sessions).get(session_id).cloned()
    }

    fn for_matching_sessions(&self, session_id: &str, mut f: impl FnMut(&Arc<SessionState>)) {
        if !session_id.is_empty() {
            if let Some(s) = self.get_session(session_id) {
                f(&s);
            }
            return;
        }
        let all: Vec<Arc<SessionState>> = read_unpoison(&self.sessions).values().cloned().collect();
        for s in all {
            f(&s);
        }
    }

    /// Emits `Incoming` signal on the session's P2P D-Bus connection for its CID=4 listener.
    pub fn trigger_local_gatt_probe(&self, session: &Arc<SessionState>) {
        let listener_id = {
            let mut st = lock_unpoison(&session.inner);
            if st.gatt_client.is_some() || st.local_att_probing {
                return;
            }
            let Some(lid) = st.local_att_listener_id else {
                return;
            };
            st.local_att_probing = true;
            lid
        };
        let token = self.alloc_id();
        lock_unpoison(&self.pending_accepts).insert(
            token,
            PendingAccept::LocalAttProbe {
                session_id: session.id.clone(),
            },
        );
        let bd = self.controller_bdaddr().to_vec();
        if !session.send_signal(BtSignal::Incoming {
            listener_id,
            token,
            peer_bdaddr: bd,
            peer_addr_type: ADDR_TYPE_LE_PUBLIC,
            mtu: 517,
        }) {
            lock_unpoison(&self.pending_accepts).remove(&token);
            lock_unpoison(&session.inner).local_att_probing = false;
        }
    }

    pub fn push_adapter_changed(&self, info: &NativeAdapterInfo) {
        let prev = self.adapter.get();
        self.adapter.update(info.clone());
        let all: Vec<Arc<SessionState>> = read_unpoison(&self.sessions).values().cloned().collect();
        for s in all {
            let (old_settings, new_settings, conn_count) = {
                let mut st = lock_unpoison(&s.inner);
                let old_s = SessionState::current_settings_locked(&st, &prev);
                if !info.name.is_empty() && st.local_name == DEFAULT_CONTROLLER_NAME {
                    st.local_name = info.name.clone();
                }
                if info.class_of_device != 0 && st.dev_class == [0; 3] {
                    let c = info.class_of_device;
                    st.dev_class = [c as u8, (c >> 8) as u8, (c >> 16) as u8];
                }
                let new_s = SessionState::current_settings_locked(&st, info);
                (old_s, new_s, st.active_conns.len() as u16)
            };
            let (bd, flags, cnt) = self.adapter.snapshot(conn_count);
            s.send_signal(BtSignal::AdapterChanged {
                bdaddr: bd,
                flags,
                conn_count: cnt,
            });
            if new_settings != old_settings {
                s.broadcast_mgmt_critical(MGMT_EV_NEW_SETTINGS, &new_settings.to_le_bytes());
            }
        }
    }

    pub fn push_device_found(&self, session_id: &str, ev: &NativeDeviceFound) {
        let Some(bdaddr) = parse_bdaddr(&ev.address) else {
            return;
        };
        let mut flags = ev.flags;
        if !ev.connectable {
            flags |= MGMT_DEV_FOUND_NOT_CONNECTABLE;
        }
        let payload = encode_device_found(
            bdaddr,
            ev.address_type,
            ev.rssi.clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8,
            flags,
            &ev.eir_data,
        );
        self.for_matching_sessions(session_id, |s| {
            s.broadcast_mgmt_scan(MGMT_EV_DEVICE_FOUND, &payload);
        });
    }

    pub fn push_discovery_changed(&self, session_id: &str, discovering: bool, transport_mask: u32) {
        let mask = transport_mask as u8;
        self.for_matching_sessions(session_id, |s| {
            s.broadcast_mgmt_critical(MGMT_EV_DISCOVERING, &[mask, u8::from(discovering)]);
        });
    }

    pub fn push_bond_changed(&self, address: &str, address_type: u8, bonded: bool) {
        if bonded {
            return;
        }
        let Some(bdaddr) = parse_bdaddr(address) else {
            return;
        };
        let payload = encode_addr(bdaddr, address_type);
        self.for_matching_sessions("", |s| {
            s.broadcast_mgmt_critical(MGMT_EV_DEVICE_UNPAIRED, &payload);
        });
    }

    pub fn push_gatt_notification(
        &self,
        session_id: &str,
        conn_id: &str,
        value_handle: u32,
        data: Vec<u8>,
        indication: bool,
    ) {
        let Some(session) = self.get_session(session_id) else {
            return;
        };
        let bridge = lock_unpoison(&session.inner)
            .gatt_servers
            .get(conn_id)
            .cloned();
        if let Some(b) = bridge {
            b.push_notification(value_handle as u16, data, indication);
        }
    }

    pub fn push_gatt_disconnected(&self, session_id: &str, conn_id: &str, _reason: u32) {
        let Some(session) = self.get_session(session_id) else {
            return;
        };
        let bridge = lock_unpoison(&session.inner).gatt_servers.remove(conn_id);
        if let Some(b) = bridge {
            b.close(false);
        }
    }

    pub fn push_peripheral_connection(
        &self,
        session_id: &str,
        address: &str,
        address_type: u8,
        connected: bool,
    ) {
        let Some(bdaddr) = parse_bdaddr(address) else {
            return;
        };
        self.for_matching_sessions(session_id, |s| {
            s.record_connection(bdaddr, address_type, connected);
        });
    }

    pub fn push_gatt_server_request(&self, session_id: &str, req: NativeGattServerRequest) {
        let client = self
            .get_session(session_id)
            .and_then(|s| lock_unpoison(&s.inner).gatt_client.clone());
        if let Some(c) = client {
            c.proxy_request(req);
        } else if !(req.op_kind == 1 && !req.response_needed) {
            self.host
                .gatt_server_reply(session_id.to_owned(), req.request_id, 0x0E, Vec::new());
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
        let session_id = lock_unpoison(&self.listeners)
            .get(&listener_id)
            .map(|e| e.session_id.clone());
        let Some(session_id) = session_id else { return };
        let Some(session) = self.get_session(&session_id) else {
            return;
        };
        let peer_bdaddr = parse_bdaddr(peer_address).unwrap_or([0; 6]);
        let mtu_u16 = mtu.min(u32::from(u16::MAX)) as u16;
        let token = self.alloc_id();
        lock_unpoison(&self.pending_accepts).insert(
            token,
            PendingAccept::HostStream {
                session_id,
                incoming_id,
                mtu: mtu_u16,
                peer_bdaddr,
                peer_addr_type,
            },
        );
        if !session.send_signal(BtSignal::Incoming {
            listener_id,
            token,
            peer_bdaddr: peer_bdaddr.to_vec(),
            peer_addr_type,
            mtu: mtu_u16,
        }) {
            lock_unpoison(&self.pending_accepts).remove(&token);
        }
    }

    pub async fn shutdown(&self) {
        let dbus_srv = lock_unpoison(&self.dbus_server).take();
        if let Some(s) = dbus_srv {
            s.shutdown().await;
        }
        let ids: Vec<String> = read_unpoison(&self.sessions).keys().cloned().collect();
        for id in ids {
            self.unregister_session(&id);
        }
        let reactor = lock_unpoison(&self.reactor).take();
        if let Some(mut r) = reactor {
            let _ = tokio::task::spawn_blocking(move || r.stop()).await;
        }
    }
}

struct BtClientGuard {
    session: Arc<SessionState>,
    signal_rx: Option<tokio::sync::mpsc::UnboundedReceiver<BtSignal>>,
    pump_task: Option<tokio::task::JoinHandle<()>>,
}

struct BtClientHandler(Arc<BluetoothServer>);

impl ClientHandler for BtClientHandler {
    type Iface = BluetoothInterface;
    type Guard = BtClientGuard;

    fn on_accept(&self, stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        let session_id = format!("s-{}", self.0.alloc_id());
        let (session, signal_rx) = SessionState::new(session_id, &self.0.adapter_info());
        // Register before handshake completes so immediate post-handshake RPCs (e.g. Listen)
        // never race ahead of session visibility.
        self.0.register_session(Arc::clone(&session));
        let svc = Arc::new(BtSession {
            server: Arc::clone(&self.0),
            session: Arc::clone(&session),
            stop_rx,
        });
        (
            BluetoothInterface::new(svc),
            BtClientGuard {
                session,
                signal_rx: Some(signal_rx),
                pump_task: None,
            },
        )
    }

    fn on_connected(&self, guard: &mut Self::Guard, conn: Connection) {
        if let Some(rx) = guard.signal_rx.take() {
            guard.pump_task = Some(self.0.rt.spawn(run_bt_signal_pump(conn, rx)));
        }
    }

    fn on_disconnected(&self, mut guard: Self::Guard) {
        if let Some(task) = guard.pump_task.take() {
            task.abort();
        }
        self.0.unregister_session(&guard.session.id);
    }
}

async fn run_bt_signal_pump(
    conn: Connection,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<BtSignal>,
) {
    let Ok(emitter) = SignalEmitter::new(&conn, DBUS_OBJECT_PATH) else {
        return;
    };
    while let Some(sig) = rx.recv().await {
        let res = match sig {
            BtSignal::AdapterChanged {
                bdaddr,
                flags,
                conn_count,
            } => BluetoothInterface::adapter_changed(&emitter, bdaddr, flags, conn_count).await,
            BtSignal::Incoming {
                listener_id,
                token,
                peer_bdaddr,
                peer_addr_type,
                mtu,
            } => {
                BluetoothInterface::incoming(
                    &emitter,
                    listener_id,
                    token,
                    peer_bdaddr,
                    peer_addr_type,
                    mtu,
                )
                .await
            }
        };
        if res.is_err() {
            break;
        }
    }
}
