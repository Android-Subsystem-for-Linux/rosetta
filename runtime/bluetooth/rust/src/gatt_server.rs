//! BlueZ `bt_gatt_server` + `gatt_db` bridge translating guest ATT PDUs on a `SOCK_SEQPACKET`
//! FD directly into `BluetoothHost` async GATT Client calls.

use std::{
    collections::HashMap,
    ffi::{c_uint, c_void},
    os::fd::{IntoRawFd, OwnedFd},
    ptr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use asl_bluez::{ReactorPoster, sys};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
};

use crate::{
    bluez_att::{BluezAttHandle, clone_arc_from_raw},
    gatt_db::populate_gatt_db,
    types::{BluetoothHost, NativeGattDatabase, lock_unpoison},
};

const ATT_DEFAULT_MTU: u16 = 23;
const ATT_MAX_MTU: u16 = 517;
const ATT_ERR_INVALID_OFFSET: u8 = 0x07;
const ATT_ERR_INVALID_PDU: u8 = 0x04;
const CCCD_UUID: &str = "00002902-0000-1000-8000-00805f9b34fb";
const WRITE_CMD_QUEUE_DEPTH: usize = 16;

#[derive(Clone, Copy)]
struct AttrMeta {
    char_val_handle: u16,
    is_cccd: bool,
}

enum WriteCmdItem {
    Write { handle: u16, value: Vec<u8> },
    Barrier(oneshot::Sender<()>),
}

struct ReactorServer {
    att: BluezAttHandle<GattServerInner>,
    server: *mut sys::bt_gatt_server,
}

// SAFETY: `server` is exclusively accessed on the single `asl-bt-reactor` thread.
unsafe impl Send for ReactorServer {}

struct BridgeCache {
    read_handle: u16,
    read_value: Option<Vec<u8>>,
    cccd_state: HashMap<u16, u16>,
}

struct GattServerInner {
    poster: ReactorPoster,
    rt: Handle,
    host: Arc<dyn BluetoothHost>,
    session_id: String,
    conn_id: String,
    peer_bdaddr: [u8; 6],
    peer_addr_type: u8,
    attrs: HashMap<u16, AttrMeta>,
    write_cmd_tx: Mutex<Option<mpsc::Sender<WriteCmdItem>>>,
    cache: Mutex<BridgeCache>,
    closed: AtomicBool,
    reactor_objs: Mutex<Option<ReactorServer>>,
    on_closed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

pub struct GattServerBridge {
    inner: Arc<GattServerInner>,
}

pub struct GattServerParams {
    pub session_id: String,
    pub conn_id: String,
    pub peer_bdaddr: [u8; 6],
    pub peer_addr_type: u8,
    pub mtu: u16,
    pub database: NativeGattDatabase,
}

impl GattServerBridge {
    pub fn start(
        poster: &ReactorPoster,
        rt: &Handle,
        host: Arc<dyn BluetoothHost>,
        params: GattServerParams,
        fd: OwnedFd,
        on_closed: impl FnOnce() + Send + 'static,
    ) -> Result<Arc<Self>, String> {
        let mut attrs = HashMap::new();
        for svc in &params.database.services {
            for ch in &svc.characteristics {
                let val_h = ch.value_handle as u16;
                attrs.insert(
                    val_h,
                    AttrMeta {
                        char_val_handle: val_h,
                        is_cccd: false,
                    },
                );
                for desc in &ch.descriptors {
                    let is_cccd = desc.uuid.eq_ignore_ascii_case(CCCD_UUID)
                        || desc.uuid.eq_ignore_ascii_case("2902");
                    attrs.insert(
                        desc.handle as u16,
                        AttrMeta {
                            char_val_handle: val_h,
                            is_cccd,
                        },
                    );
                }
            }
        }

        let (write_cmd_tx, write_cmd_rx) = mpsc::channel(WRITE_CMD_QUEUE_DEPTH);
        let inner = Arc::new(GattServerInner {
            poster: poster.clone(),
            rt: rt.clone(),
            host,
            session_id: params.session_id,
            conn_id: params.conn_id,
            peer_bdaddr: params.peer_bdaddr,
            peer_addr_type: params.peer_addr_type,
            attrs,
            write_cmd_tx: Mutex::new(Some(write_cmd_tx)),
            cache: Mutex::new(BridgeCache {
                read_handle: 0,
                read_value: None,
                cccd_state: HashMap::new(),
            }),
            closed: AtomicBool::new(false),
            reactor_objs: Mutex::new(None),
            on_closed: Mutex::new(Some(Box::new(on_closed))),
        });

        // Pass `Weak` to avoid an `Arc` cycle (`GattServerInner -> write_cmd_tx -> worker -> Arc`).
        rt.spawn(run_write_cmd_worker(Arc::downgrade(&inner), write_cmd_rx));

        let raw_fd = fd.into_raw_fd();
        let setup_inner = Arc::clone(&inner);
        let mtu = params.mtu.clamp(ATT_DEFAULT_MTU, ATT_MAX_MTU);
        let db_spec = params.database;
        let setup_res = poster
            .call_sync(move || setup_reactor_server(&setup_inner, &db_spec, raw_fd, mtu))
            .map_err(|e| format!("bluez reactor stopped: {e}"))?;
        if let Err(err) = setup_res {
            inner.closed.store(true, Ordering::Release);
            lock_unpoison(&inner.write_cmd_tx).take();
            return Err(err);
        }
        Ok(Arc::new(Self { inner }))
    }

    pub fn peer_bdaddr(&self) -> [u8; 6] {
        self.inner.peer_bdaddr
    }

    pub fn peer_addr_type(&self) -> u8 {
        self.inner.peer_addr_type
    }

    pub fn push_notification(&self, value_handle: u16, data: Vec<u8>, indication: bool) {
        if self.inner.closed.load(Ordering::Acquire) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let _ = self.inner.poster.post(move || {
            if inner.closed.load(Ordering::Acquire) {
                return;
            }
            let guard = lock_unpoison(&inner.reactor_objs);
            let Some(objs) = guard.as_ref() else { return };
            let len = data.len().min(usize::from(u16::MAX)) as u16;
            let ptr = if len == 0 { ptr::null() } else { data.as_ptr() };
            // SAFETY: Executing on `asl-bt-reactor` with a live `bt_gatt_server`.
            unsafe {
                if indication {
                    sys::bt_gatt_server_send_indication(
                        objs.server,
                        value_handle,
                        ptr,
                        len,
                        None,
                        ptr::null_mut(),
                        None,
                    );
                } else {
                    sys::bt_gatt_server_send_notification(
                        objs.server,
                        value_handle,
                        ptr,
                        len,
                        false,
                    );
                }
            }
        });
    }

    pub fn close(&self, notify_host: bool) {
        close_inner(&self.inner, notify_host);
    }
}

impl Drop for GattServerBridge {
    fn drop(&mut self) {
        self.close(false);
    }
}

fn close_inner(inner: &Arc<GattServerInner>, notify_host: bool) {
    if inner.closed.swap(true, Ordering::AcqRel) {
        return;
    }
    lock_unpoison(&inner.write_cmd_tx).take();
    if notify_host {
        inner
            .host
            .gatt_disconnect(inner.session_id.clone(), inner.conn_id.clone());
    }
    if let Some(cb) = lock_unpoison(&inner.on_closed).take() {
        cb();
    }
    let teardown = Arc::clone(inner);
    let _ = inner.poster.post(move || {
        if let Some(objs) = lock_unpoison(&teardown.reactor_objs).take() {
            // SAFETY: Executing exclusively on `asl-bt-reactor`.
            unsafe {
                sys::bt_gatt_server_unref(objs.server);
                objs.att.teardown();
            }
        }
    });
}

fn setup_reactor_server(
    inner: &Arc<GattServerInner>,
    db_spec: &NativeGattDatabase,
    raw_fd: i32,
    mtu: u16,
) -> Result<(), String> {
    // SAFETY: Executing exclusively on `asl-bt-reactor`.
    unsafe {
        let att = BluezAttHandle::open(
            inner,
            raw_fd,
            |db, ud| populate_gatt_db(db, db_spec, Some(on_db_read), Some(on_db_write), ud),
            Some(on_att_disconnect),
        )?;
        let server = sys::bt_gatt_server_new(att.db, att.att, mtu, 0);
        if server.is_null() {
            att.teardown();
            return Err("bt_gatt_server_new returned null".to_owned());
        }
        sys::bt_gatt_server_set_permissions(server, false);
        *lock_unpoison(&inner.reactor_objs) = Some(ReactorServer { att, server });
    }
    Ok(())
}

unsafe extern "C" fn on_att_disconnect(_err: i32, user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` is kept alive by `BluezAttHandle` until teardown.
        close_inner(
            &unsafe { clone_arc_from_raw::<GattServerInner>(user_data) },
            true,
        );
    }
}

unsafe extern "C" fn on_db_read(
    attrib: *mut sys::gatt_db_attribute,
    id: c_uint,
    offset: u16,
    _opcode: u8,
    _att: *mut sys::bt_att,
    user_data: *mut c_void,
) {
    // SAFETY: `user_data` and `attrib` are valid on `asl-bt-reactor`.
    let inner = unsafe { clone_arc_from_raw::<GattServerInner>(user_data) };
    // SAFETY: Valid `attrib` provided by BlueZ `gatt_db`.
    let handle = unsafe { sys::gatt_db_attribute_get_handle(attrib) };
    let is_cccd = inner.attrs.get(&handle).is_some_and(|m| m.is_cccd);
    let attrib_addr = attrib as usize;
    let rt = inner.rt.clone();

    rt.spawn(async move {
        let res = read_attribute(&inner, handle, is_cccd, offset).await;
        let finish_inner = Arc::clone(&inner);
        let _ = inner.poster.post(move || {
            if finish_inner.closed.load(Ordering::Acquire) {
                return;
            }
            let attr_ptr = attrib_addr as *mut sys::gatt_db_attribute;
            match res {
                Ok(slice) => {
                    let ptr = if slice.is_empty() {
                        ptr::null()
                    } else {
                        slice.as_ptr()
                    };
                    // SAFETY: `finish_inner` is still open on `asl-bt-reactor`.
                    unsafe {
                        sys::gatt_db_attribute_read_result(attr_ptr, id, 0, ptr, slice.len())
                    };
                }
                Err(att_err) => {
                    // SAFETY: `finish_inner` is still open on `asl-bt-reactor`.
                    unsafe {
                        sys::gatt_db_attribute_read_result(
                            attr_ptr,
                            id,
                            i32::from(att_err),
                            ptr::null(),
                            0,
                        );
                    }
                }
            }
        });
    });
}

unsafe extern "C" fn on_db_write(
    attrib: *mut sys::gatt_db_attribute,
    id: c_uint,
    _offset: u16,
    value: *const u8,
    len: usize,
    opcode: u8,
    _att: *mut sys::bt_att,
    user_data: *mut c_void,
) {
    // SAFETY: `user_data` and `attrib` are valid on `asl-bt-reactor`.
    let inner = unsafe { clone_arc_from_raw::<GattServerInner>(user_data) };
    // SAFETY: Valid `attrib` provided by BlueZ `gatt_db`.
    let handle = unsafe { sys::gatt_db_attribute_get_handle(attrib) };
    let data = if len == 0 || value.is_null() {
        Vec::new()
    } else {
        // SAFETY: BlueZ guarantees `value` has `len` readable bytes.
        unsafe { std::slice::from_raw_parts(value, len) }.to_vec()
    };

    {
        let mut cache = lock_unpoison(&inner.cache);
        if cache.read_handle == handle {
            cache.read_handle = 0;
            cache.read_value = None;
        }
    }

    let meta = inner.attrs.get(&handle).copied().unwrap_or(AttrMeta {
        char_val_handle: handle,
        is_cccd: false,
    });
    if opcode == sys::BT_ATT_OP_WRITE_CMD as u8 && !meta.is_cccd {
        // SAFETY: Valid `attrib` and `id` passed by BlueZ `gatt_db`.
        unsafe { sys::gatt_db_attribute_write_result(attrib, id, 0) };
        let sent = lock_unpoison(&inner.write_cmd_tx)
            .as_ref()
            .is_some_and(|tx| {
                tx.try_send(WriteCmdItem::Write {
                    handle,
                    value: data,
                })
                .is_ok()
            });
        if !sent {
            log::warn!(
                "bluetooth: dropping write_cmd on conn={} handle={handle:#x}",
                inner.conn_id
            );
        }
        return;
    }

    let attrib_addr = attrib as usize;
    let rt = inner.rt.clone();
    rt.spawn(async move {
        let status = write_attribute(&inner, handle, meta, data).await;
        let finish_inner = Arc::clone(&inner);
        let _ = inner.poster.post(move || {
            if !finish_inner.closed.load(Ordering::Acquire) {
                // SAFETY: `finish_inner` is still open on `asl-bt-reactor`.
                unsafe {
                    sys::gatt_db_attribute_write_result(
                        attrib_addr as *mut sys::gatt_db_attribute,
                        id,
                        i32::from(status),
                    );
                }
            }
        });
    });
}

async fn run_write_cmd_worker(
    inner_weak: Weak<GattServerInner>,
    mut rx: mpsc::Receiver<WriteCmdItem>,
) {
    while let Some(item) = rx.recv().await {
        match item {
            WriteCmdItem::Write { handle, value } => {
                let Some(inner) = inner_weak.upgrade() else {
                    break;
                };
                if inner.closed.load(Ordering::Acquire) {
                    continue;
                }
                let _ = inner
                    .host
                    .gatt_write(
                        inner.session_id.clone(),
                        inner.conn_id.clone(),
                        u32::from(handle),
                        value,
                        true,
                    )
                    .await;
            }
            WriteCmdItem::Barrier(tx) => {
                let _ = tx.send(());
            }
        }
    }
}

async fn flush_write_cmds(inner: &GattServerInner) {
    let tx = lock_unpoison(&inner.write_cmd_tx).clone();
    let Some(tx) = tx else {
        return;
    };
    let (barrier_tx, barrier_rx) = oneshot::channel();
    if tx.send(WriteCmdItem::Barrier(barrier_tx)).await.is_ok() {
        let _ = barrier_rx.await;
    }
}

async fn read_attribute(
    inner: &GattServerInner,
    handle: u16,
    is_cccd: bool,
    offset: u16,
) -> Result<Vec<u8>, u8> {
    flush_write_cmds(inner).await;

    let cached = (offset > 0)
        .then(|| {
            let cache = lock_unpoison(&inner.cache);
            (cache.read_handle == handle)
                .then(|| cache.read_value.clone())
                .flatten()
        })
        .flatten();

    let full = if let Some(val) = cached {
        val
    } else {
        let res = inner
            .host
            .gatt_read(
                inner.session_id.clone(),
                inner.conn_id.clone(),
                u32::from(handle),
            )
            .await;
        if res.att_status != 0 {
            if is_cccd {
                lock_unpoison(&inner.cache)
                    .cccd_state
                    .get(&handle)
                    .copied()
                    .unwrap_or(0)
                    .to_le_bytes()
                    .to_vec()
            } else {
                return Err(res.att_status as u8);
            }
        } else {
            let mut cache = lock_unpoison(&inner.cache);
            cache.read_handle = handle;
            cache.read_value = Some(res.value.clone());
            res.value
        }
    };

    let off = usize::from(offset);
    if off > full.len() {
        return Err(ATT_ERR_INVALID_OFFSET);
    }
    Ok(full[off..].to_vec())
}

async fn write_attribute(
    inner: &GattServerInner,
    handle: u16,
    meta: AttrMeta,
    value: Vec<u8>,
) -> u8 {
    flush_write_cmds(inner).await;
    if meta.is_cccd {
        if value.len() != 2 {
            return ATT_ERR_INVALID_PDU;
        }
        let bits = u16::from_le_bytes([value[0], value[1]]);
        let st = inner
            .host
            .gatt_set_notify(
                inner.session_id.clone(),
                inner.conn_id.clone(),
                u32::from(meta.char_val_handle),
                bits & 0x0001 != 0,
                bits & 0x0002 != 0,
            )
            .await;
        if st == 0 {
            lock_unpoison(&inner.cache).cccd_state.insert(handle, bits);
        }
        st as u8
    } else {
        inner
            .host
            .gatt_write(
                inner.session_id.clone(),
                inner.conn_id.clone(),
                u32::from(handle),
                value,
                false,
            )
            .await as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::atomic::AtomicU32, time::Duration};

    use asl_bluez::BluezReactor;

    use crate::{stream::seqpacket_pair, tests::MockHost, types::ADDR_TYPE_LE_PUBLIC};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnect_breaks_arc_cycle_and_drops_host() {
        let (mut reactor, poster) = BluezReactor::start().expect("start reactor");
        let (sync_tx, _sync_rx) = mpsc::unbounded_channel();
        let (reply_tx, _reply_rx) = mpsc::unbounded_channel();
        let (release_tx, _release_rx) = mpsc::unbounded_channel();
        let host: Arc<dyn BluetoothHost> = Arc::new(MockHost {
            active_sessions: AtomicU32::new(0),
            gatt_vals: Mutex::new(HashMap::new()),
            gatt_op_log: Mutex::new(Vec::new()),
            adv_seen: Mutex::new(None),
            last_session_id: Mutex::new(String::new()),
            sync_tx,
            reply_tx,
            release_tx,
        });
        let host_weak = Arc::downgrade(&host);

        let (host_fd, guest_fd) = seqpacket_pair().expect("seqpacket_pair");
        let bridge = GattServerBridge::start(
            &poster,
            &tokio::runtime::Handle::current(),
            host,
            GattServerParams {
                session_id: "s-1".to_owned(),
                conn_id: "c-1".to_owned(),
                peer_bdaddr: [1, 2, 3, 4, 5, 6],
                peer_addr_type: ADDR_TYPE_LE_PUBLIC,
                mtu: 247,
                database: NativeGattDatabase::default(),
            },
            host_fd,
            || {},
        )
        .expect("start bridge");
        let inner_weak = Arc::downgrade(&bridge.inner);

        // Closing guest FD triggers ATT disconnect -> close_inner -> reactor teardown -> drop.
        drop(guest_fd);
        drop(bridge);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while inner_weak.strong_count() > 0 || host_weak.strong_count() > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "Arc cycle leaked GattServerInner (strong={}) or BluetoothHost (strong={})",
                inner_weak.strong_count(),
                host_weak.strong_count()
            );
            let _ = poster.call_sync(|| ());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        tokio::task::spawn_blocking(move || reactor.stop())
            .await
            .expect("stop reactor");
    }
}
