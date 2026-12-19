//! P2P D-Bus interface `dev.asl.Bluetooth1` served per container session at `/dev/asl/Bluetooth`.

use std::sync::Arc;

use tokio::sync::watch;
use zbus::{OwnedFd as ZbusOwnedFd, fdo, object_server::SignalEmitter};

use crate::{
    gatt_client::GattClientBridge,
    gatt_server::{GattServerBridge, GattServerParams},
    sdp::SdpResponder,
    server::{BluetoothServer, ListenerEntry, PendingAccept},
    session::{SessionState, StreamRelay},
    stream::{seqpacket_pair, spawn_mgmt_pump, spawn_sdp_pump, spawn_stream_pump},
    types::{
        ADDR_TYPE_BREDR, ADDR_TYPE_LE_PUBLIC, NativeStreamHandle, SPP_UUID, TRANSPORT_L2CAP_LE,
        TRANSPORT_RFCOMM, format_bdaddr, lock_unpoison, parse_bdaddr,
    },
};

pub const DBUS_OBJECT_PATH: &str = "/dev/asl/Bluetooth";
pub const DBUS_INTERFACE_NAME: &str = "dev.asl.Bluetooth1";

const BTPROTO_L2CAP: u16 = 0;
const BTPROTO_RFCOMM: u16 = 3;
const L2CAP_PSM_SDP: u16 = 1;
const L2CAP_CID_ATT: u16 = 4;
const HCI_CTL_UP: u8 = 1;
const LINUX_ERFKILL: i32 = 132;

pub(crate) fn dbus_errno(errno: i32) -> fdo::Error {
    fdo::Error::Failed(format!("errno:{errno}"))
}

pub(crate) struct BtSessionIface {
    pub server: Arc<BluetoothServer>,
    pub session: Arc<SessionState>,
    pub stop_rx: watch::Receiver<bool>,
}

#[zbus::interface(name = "dev.asl.Bluetooth1")]
impl BtSessionIface {
    async fn get_adapter_info(&self) -> (Vec<u8>, u16, u16) {
        let count = self.session.active_conns_snapshot().len() as u16;
        self.server.adapter_state().snapshot(count)
    }

    async fn get_conn_list(&self) -> Vec<(Vec<u8>, u8, u8)> {
        self.session
            .active_conns_snapshot()
            .into_iter()
            .map(|c| (c.bdaddr.to_vec(), c.addr_type, c.link_type))
            .collect()
    }

    async fn hci_dev_ctl(&self, ctl: u8) -> fdo::Result<()> {
        let adapter = self.server.adapter_info();
        if ctl == HCI_CTL_UP && adapter.powered && adapter.permission_granted {
            Ok(())
        } else {
            Err(dbus_errno(LINUX_ERFKILL))
        }
    }

    async fn open_mgmt(&self) -> fdo::Result<ZbusOwnedFd> {
        let (host_fd, guest_fd) = seqpacket_pair().map_err(|_| dbus_errno(libc::EMFILE))?;
        spawn_mgmt_pump(
            host_fd,
            self.stop_rx.clone(),
            Arc::clone(&self.server),
            Arc::clone(&self.session),
        )
        .map_err(|_| dbus_errno(libc::EIO))?;
        Ok(ZbusOwnedFd::from(guest_fd))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus dev.asl.Bluetooth1.Connect wire signature"
    )]
    async fn connect(
        &self,
        proto: u16,
        bdaddr: Vec<u8>,
        bdaddr_type: u8,
        psm: u16,
        cid: u16,
        channel: u8,
        sec_level: u8,
    ) -> fdo::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        let peer_bdaddr: [u8; 6] = bdaddr
            .as_slice()
            .try_into()
            .map_err(|_| dbus_errno(libc::EINVAL))?;

        if proto == BTPROTO_L2CAP && cid == L2CAP_CID_ATT {
            self.connect_gatt(peer_bdaddr, bdaddr_type).await
        } else if proto == BTPROTO_L2CAP && psm == L2CAP_PSM_SDP {
            self.connect_sdp(peer_bdaddr, bdaddr_type).await
        } else if proto == BTPROTO_RFCOMM || (proto == BTPROTO_L2CAP && psm != 0) {
            self.connect_stream(proto, peer_bdaddr, psm, channel, sec_level)
                .await
        } else {
            Err(dbus_errno(libc::EOPNOTSUPP))
        }
    }

    async fn listen(
        &self,
        proto: u16,
        _psm: u16,
        cid: u16,
        _channel: u8,
        sec_level: u8,
    ) -> fdo::Result<(u64, u16)> {
        let listener_id = self.server.alloc_id();
        let is_local_att = proto == BTPROTO_L2CAP && cid == L2CAP_CID_ATT;

        let assigned_psm = if is_local_att {
            lock_unpoison(&self.session.inner).local_att_listener_id = Some(listener_id);
            0u16
        } else if proto == BTPROTO_RFCOMM || proto == BTPROTO_L2CAP {
            let transport = if proto == BTPROTO_RFCOMM {
                TRANSPORT_RFCOMM
            } else {
                TRANSPORT_L2CAP_LE
            };
            let psm = self
                .server
                .host()
                .listen_stream(
                    self.session.id.clone(),
                    listener_id,
                    transport,
                    SPP_UUID.to_owned(),
                    format!("ASL-BT-{listener_id}"),
                    sec_level >= 2,
                )
                .await
                .map_err(|_| dbus_errno(libc::EADDRINUSE))?;
            psm as u16
        } else {
            return Err(dbus_errno(libc::EOPNOTSUPP));
        };

        lock_unpoison(&self.server.listeners).insert(
            listener_id,
            ListenerEntry {
                session_id: self.session.id.clone(),
                is_local_att,
            },
        );
        lock_unpoison(&self.session.inner)
            .listener_ids
            .insert(listener_id);
        Ok((listener_id, assigned_psm))
    }

    async fn close_listener(&self, listener_id: u64) -> fdo::Result<()> {
        self.server.remove_listener(&self.session, listener_id);
        Ok(())
    }

    async fn accept(&self, token: u64) -> fdo::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        let pending = lock_unpoison(&self.server.pending_accepts)
            .remove(&token)
            .ok_or_else(|| dbus_errno(libc::ENOENT))?;

        match pending {
            PendingAccept::LocalAttProbe { session_id } if session_id == self.session.id => {
                let (host_fd, guest_fd) = seqpacket_pair().map_err(|_| dbus_errno(libc::EMFILE))?;
                let session_cb = Arc::clone(&self.session);
                let client = GattClientBridge::start(
                    self.server.poster(),
                    self.server.rt().clone(),
                    Arc::clone(self.server.host()),
                    self.session.id.clone(),
                    host_fd,
                    move || {
                        let mut st = lock_unpoison(&session_cb.inner);
                        st.gatt_client.take();
                        st.local_att_probing = false;
                    },
                )
                .map_err(|err| {
                    log::warn!("bluetooth: start GattClientBridge failed: {err}");
                    lock_unpoison(&self.session.inner).local_att_probing = false;
                    dbus_errno(libc::EIO)
                })?;
                {
                    let mut st = lock_unpoison(&self.session.inner);
                    st.gatt_client = Some(client);
                    st.local_att_probing = false;
                }
                Ok((
                    ZbusOwnedFd::from(guest_fd),
                    517,
                    self.server.controller_bdaddr().to_vec(),
                    ADDR_TYPE_LE_PUBLIC,
                ))
            }
            PendingAccept::HostStream {
                session_id,
                incoming_id,
                mtu,
                peer_bdaddr,
                peer_addr_type,
            } if session_id == self.session.id => {
                let (host_fd, guest_fd) = seqpacket_pair().map_err(|_| dbus_errno(libc::EMFILE))?;
                let relay = StreamRelay::new();
                let handle = NativeStreamHandle::new(Arc::clone(&relay));
                if self
                    .server
                    .host()
                    .accept_stream(self.session.id.clone(), incoming_id, handle)
                    .await
                    .is_err()
                {
                    relay.close();
                    return Err(dbus_errno(libc::ECONNRESET));
                }
                spawn_stream_pump(
                    host_fd,
                    self.stop_rx.clone(),
                    &self.server,
                    Arc::clone(&self.session),
                    relay,
                    peer_bdaddr,
                    peer_addr_type,
                )
                .map_err(|_| dbus_errno(libc::EIO))?;
                Ok((
                    ZbusOwnedFd::from(guest_fd),
                    mtu.max(23),
                    peer_bdaddr.to_vec(),
                    peer_addr_type,
                ))
            }
            _ => Err(dbus_errno(libc::ENOENT)),
        }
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

impl BtSessionIface {
    async fn connect_gatt(
        &self,
        peer_bdaddr: [u8; 6],
        bdaddr_type: u8,
    ) -> fdo::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        let info = self
            .server
            .host()
            .gatt_connect(
                self.session.id.clone(),
                format_bdaddr(peer_bdaddr),
                bdaddr_type,
            )
            .await
            .map_err(|_| dbus_errno(libc::ECONNREFUSED))?;

        let (host_fd, guest_fd) = seqpacket_pair().map_err(|_| {
            self.server
                .host()
                .gatt_disconnect(self.session.id.clone(), info.conn_id.clone());
            dbus_errno(libc::EMFILE)
        })?;
        let mtu = (info.mtu as u16).clamp(23, 517);
        let conn_id = info.conn_id.clone();
        let session_cb = Arc::clone(&self.session);
        let conn_id_cb = conn_id.clone();

        let bridge = GattServerBridge::start(
            self.server.poster(),
            self.server.rt(),
            Arc::clone(self.server.host()),
            GattServerParams {
                session_id: self.session.id.clone(),
                conn_id: conn_id.clone(),
                peer_bdaddr,
                mtu,
                database: info.database,
            },
            host_fd,
            move || {
                lock_unpoison(&session_cb.inner)
                    .gatt_servers
                    .remove(&conn_id_cb);
                session_cb.record_connection(peer_bdaddr, bdaddr_type, false);
            },
        )
        .map_err(|err| {
            log::warn!("bluetooth: start GattServerBridge failed: {err}");
            self.server
                .host()
                .gatt_disconnect(self.session.id.clone(), conn_id.clone());
            dbus_errno(libc::EIO)
        })?;

        lock_unpoison(&self.session.inner)
            .gatt_servers
            .insert(conn_id, bridge);
        self.session
            .record_connection(peer_bdaddr, bdaddr_type, true);
        Ok((
            ZbusOwnedFd::from(guest_fd),
            mtu,
            peer_bdaddr.to_vec(),
            bdaddr_type,
        ))
    }

    async fn connect_sdp(
        &self,
        peer_bdaddr: [u8; 6],
        bdaddr_type: u8,
    ) -> fdo::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        let addr = format_bdaddr(peer_bdaddr);
        let uuids = self
            .server
            .host()
            .fetch_uuids(self.session.id.clone(), addr.clone(), ADDR_TYPE_BREDR)
            .await
            .unwrap_or_default();
        let responder = SdpResponder::new(&self.session.register_sdp_channels(&addr, &uuids));
        let (host_fd, guest_fd) = seqpacket_pair().map_err(|_| dbus_errno(libc::EMFILE))?;
        spawn_sdp_pump(host_fd, self.stop_rx.clone(), &self.server, responder)
            .map_err(|_| dbus_errno(libc::EIO))?;
        Ok((
            ZbusOwnedFd::from(guest_fd),
            672,
            peer_bdaddr.to_vec(),
            bdaddr_type,
        ))
    }

    async fn connect_stream(
        &self,
        proto: u16,
        peer_bdaddr: [u8; 6],
        psm: u16,
        channel: u8,
        sec_level: u8,
    ) -> fdo::Result<(ZbusOwnedFd, u16, Vec<u8>, u8)> {
        let addr = format_bdaddr(peer_bdaddr);
        let (transport, uuid) = if proto == BTPROTO_RFCOMM {
            let uuid = self
                .resolve_rfcomm_uuid(&addr, channel)
                .await
                .ok_or_else(|| dbus_errno(libc::ECONNREFUSED))?;
            (TRANSPORT_RFCOMM, uuid)
        } else {
            (TRANSPORT_L2CAP_LE, String::new())
        };

        let (host_fd, guest_fd) = seqpacket_pair().map_err(|_| dbus_errno(libc::EMFILE))?;
        let relay = StreamRelay::new();
        let handle = NativeStreamHandle::new(Arc::clone(&relay));
        let ready = self
            .server
            .host()
            .open_stream(
                self.session.id.clone(),
                transport,
                addr,
                uuid,
                u32::from(psm),
                sec_level >= 2,
                handle,
            )
            .await
            .map_err(|_| {
                relay.close();
                dbus_errno(libc::ECONNREFUSED)
            })?;

        let actual_peer = parse_bdaddr(&ready.peer_address).unwrap_or(peer_bdaddr);
        let mtu = (ready.mtu as u16).max(23);
        spawn_stream_pump(
            host_fd,
            self.stop_rx.clone(),
            &self.server,
            Arc::clone(&self.session),
            relay,
            actual_peer,
            ready.peer_address_type,
        )
        .map_err(|_| dbus_errno(libc::EIO))?;
        Ok((
            ZbusOwnedFd::from(guest_fd),
            mtu,
            actual_peer.to_vec(),
            ready.peer_address_type,
        ))
    }

    async fn resolve_rfcomm_uuid(&self, addr: &str, channel: u8) -> Option<String> {
        if let Some(u) = self.session.lookup_sdp_uuid(addr, channel) {
            return Some(u);
        }
        if let Ok(list) = self
            .server
            .host()
            .fetch_uuids(self.session.id.clone(), addr.to_owned(), ADDR_TYPE_BREDR)
            .await
            && !list.is_empty()
        {
            self.session.register_sdp_channels(addr, &list);
            if let Some(u) = self.session.lookup_sdp_uuid(addr, channel) {
                return Some(u);
            }
        }
        (channel == 1).then(|| SPP_UUID.to_owned())
    }
}
