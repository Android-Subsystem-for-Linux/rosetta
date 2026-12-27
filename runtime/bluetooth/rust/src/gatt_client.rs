//! BlueZ `bt_gatt_client` bridge introspecting a guest `bluetoothd`'s local GATT server
//! (accepted on L2CAP CID 4) and proxying remote Android Central requests to it.

use std::{
    ffi::{c_uint, c_void},
    os::fd::{IntoRawFd, OwnedFd},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use asl_bluez::{ReactorPoster, sys};
use tokio::runtime::Handle;

use crate::{
    bluez_att::{BluezAttHandle, clone_arc_from_raw, ref_from_raw},
    gatt_db::export_gatt_db,
    types::{BluetoothHost, NativeGattServerRequest, lock_unpoison},
};

const ATT_MAX_MTU: u16 = 517;
const ATT_ERR_UNLIKELY: u32 = 0x0E;

struct ReactorClient {
    att: BluezAttHandle<GattClientInner>,
    client: *mut sys::bt_gatt_client,
    ready_id: c_uint,
    nfy_id: c_uint,
    ind_id: c_uint,
    prep_session_id: c_uint,
    prep_reply: Option<PendingReply>,
}

// SAFETY: `client` is exclusively accessed on the single `asl-bt-reactor` thread.
unsafe impl Send for ReactorClient {}

struct GattClientInner {
    poster: ReactorPoster,
    rt: Handle,
    host: Arc<dyn BluetoothHost>,
    session_id: String,
    last_peer: Mutex<String>,
    closed: AtomicBool,
    reactor_objs: Mutex<Option<ReactorClient>>,
    on_closed: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

pub struct GattClientBridge {
    inner: Arc<GattClientInner>,
}

struct PendingReply {
    host: Arc<dyn BluetoothHost>,
    session_id: String,
    request_id: u32,
}

impl PendingReply {
    fn complete(self, success: bool, att_ecode: u8, value: Vec<u8>) {
        let status = if success {
            0
        } else if att_ecode != 0 {
            u32::from(att_ecode)
        } else {
            ATT_ERR_UNLIKELY
        };
        self.host
            .gatt_server_reply(self.session_id, self.request_id, status, value);
    }

    fn fail(self) {
        self.host.gatt_server_reply(
            self.session_id,
            self.request_id,
            ATT_ERR_UNLIKELY,
            Vec::new(),
        );
    }
}

struct PendingReplyCtx {
    reply: Option<PendingReply>,
}

impl GattClientBridge {
    pub fn start(
        poster: &ReactorPoster,
        rt: Handle,
        host: Arc<dyn BluetoothHost>,
        session_id: String,
        fd: OwnedFd,
        on_closed: impl FnOnce() + Send + 'static,
    ) -> Result<Arc<Self>, String> {
        let inner = Arc::new(GattClientInner {
            poster: poster.clone(),
            rt,
            host,
            session_id,
            last_peer: Mutex::new(String::new()),
            closed: AtomicBool::new(false),
            reactor_objs: Mutex::new(None),
            on_closed: Mutex::new(Some(Box::new(on_closed))),
        });

        let raw_fd = fd.into_raw_fd();
        let setup_inner = Arc::clone(&inner);
        let setup_res = poster
            .call_sync(move || setup_reactor_client(&setup_inner, raw_fd))
            .map_err(|e| format!("bluez reactor stopped: {e}"))?;
        if let Err(err) = setup_res {
            inner.closed.store(true, Ordering::Release);
            return Err(err);
        }
        Ok(Arc::new(Self { inner }))
    }

    pub fn proxy_request(&self, req: NativeGattServerRequest) {
        if self.inner.closed.load(Ordering::Acquire) {
            if !(req.op_kind == 1 && !req.response_needed) {
                self.inner.host.gatt_server_reply(
                    self.inner.session_id.clone(),
                    req.request_id,
                    ATT_ERR_UNLIKELY,
                    Vec::new(),
                );
            }
            return;
        }
        if !req.remote_address.is_empty() {
            *lock_unpoison(&self.inner.last_peer) = req.remote_address.clone();
        }
        let inner = Arc::clone(&self.inner);
        let fallback_host = Arc::clone(&self.inner.host);
        let fallback_sid = self.inner.session_id.clone();
        let fallback_req_id = req.request_id;
        let needs_reply = !(req.op_kind == 1 && !req.response_needed);
        if self
            .inner
            .poster
            .post(move || dispatch_server_request(&inner, &req))
            .is_err()
        {
            log::warn!("bluetooth: failed to post gatt server request to reactor");
            if needs_reply {
                fallback_host.gatt_server_reply(
                    fallback_sid,
                    fallback_req_id,
                    ATT_ERR_UNLIKELY,
                    Vec::new(),
                );
            }
        }
    }

    pub fn close(&self) {
        close_client_inner(&self.inner);
    }
}

impl Drop for GattClientBridge {
    fn drop(&mut self) {
        self.close();
    }
}

fn close_client_inner(inner: &Arc<GattClientInner>) {
    if inner.closed.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(cb) = lock_unpoison(&inner.on_closed).take() {
        cb();
    }
    let teardown = Arc::clone(inner);
    let _ = inner.poster.post(move || {
        if let Some(mut objs) = lock_unpoison(&teardown.reactor_objs).take() {
            if let Some(reply) = objs.prep_reply.take() {
                reply.fail();
            }
            // SAFETY: Executing exclusively on `asl-bt-reactor`.
            unsafe {
                if objs.ready_id != 0 {
                    sys::bt_gatt_client_ready_unregister(objs.client, objs.ready_id);
                }
                sys::bt_gatt_client_set_service_changed(objs.client, None, ptr::null_mut(), None);
                if objs.nfy_id != 0 {
                    sys::bt_att_unregister(objs.att.att, objs.nfy_id);
                }
                if objs.ind_id != 0 {
                    sys::bt_att_unregister(objs.att.att, objs.ind_id);
                }
                sys::bt_gatt_client_unref(objs.client);
                objs.att.teardown();
            }
        }
    });
}

fn setup_reactor_client(inner: &Arc<GattClientInner>, raw_fd: i32) -> Result<(), String> {
    // SAFETY: Executing exclusively on `asl-bt-reactor`.
    unsafe {
        let att = BluezAttHandle::open(inner, raw_fd, |_, _| {}, Some(on_client_disconnect))?;
        let ud = att.user_data();
        let nfy_id = sys::bt_att_register(
            att.att,
            sys::BT_ATT_OP_HANDLE_NFY as u8,
            Some(on_raw_notify),
            ud,
            None,
        );
        let ind_id = sys::bt_att_register(
            att.att,
            sys::BT_ATT_OP_HANDLE_IND as u8,
            Some(on_raw_notify),
            ud,
            None,
        );
        let client = sys::bt_gatt_client_new(att.db, att.att, ATT_MAX_MTU, 0);
        if client.is_null() {
            sys::bt_att_unregister(att.att, nfy_id);
            sys::bt_att_unregister(att.att, ind_id);
            att.teardown();
            return Err("bt_gatt_client_new returned null".to_owned());
        }
        let ready_id = sys::bt_gatt_client_ready_register(client, Some(on_client_ready), ud, None);
        sys::bt_gatt_client_set_service_changed(client, Some(on_service_changed), ud, None);
        *lock_unpoison(&inner.reactor_objs) = Some(ReactorClient {
            att,
            client,
            ready_id,
            nfy_id,
            ind_id,
            prep_session_id: 0,
            prep_reply: None,
        });
    }
    Ok(())
}

fn dispatch_server_request(inner: &GattClientInner, req: &NativeGattServerRequest) {
    let mut guard = lock_unpoison(&inner.reactor_objs);
    let Some(objs) = guard.as_mut() else {
        if !(req.op_kind == 1 && !req.response_needed) {
            inner.host.gatt_server_reply(
                inner.session_id.clone(),
                req.request_id,
                ATT_ERR_UNLIKELY,
                Vec::new(),
            );
        }
        return;
    };

    let client = objs.client;
    let (handle, offset) = (req.handle as u16, req.offset as u16);

    match req.op_kind {
        0 => {
            let ctx = make_reply_ctx(inner, req.request_id);
            // SAFETY: Executing on `asl-bt-reactor` with a live `bt_gatt_client`.
            // `on_reply_ctx_destroy` always reclaims `ctx` when `op_id != 0` (completion, cancel,
            // timeout, or disconnect).
            let op_id = unsafe {
                if offset == 0 {
                    sys::bt_gatt_client_read_value(
                        client,
                        handle,
                        Some(on_read_cb),
                        ctx,
                        Some(on_reply_ctx_destroy),
                    )
                } else {
                    sys::bt_gatt_client_read_long_value(
                        client,
                        handle,
                        offset,
                        Some(on_read_cb),
                        ctx,
                        Some(on_reply_ctx_destroy),
                    )
                }
            };
            finish_or_reject(op_id, ctx);
        }
        1 => {
            let val_ptr = if req.value.is_empty() {
                ptr::null()
            } else {
                req.value.as_ptr()
            };
            let val_len = req.value.len().min(usize::from(u16::MAX)) as u16;
            if !req.response_needed {
                // SAFETY: Executing on `asl-bt-reactor` with live `client`.
                unsafe {
                    sys::bt_gatt_client_write_without_response(
                        client, handle, false, val_ptr, val_len,
                    );
                }
                return;
            }
            if req.prepared_write {
                // BlueZ `bt_gatt_client_prepare_write` overwrites `req->data` on chained prepares
                // or `write_execute` without calling the prior `destroy`; track the pending reply
                // on `ReactorClient` instead of leaking a raw `Box`.
                if let Some(prev) = objs.prep_reply.replace(PendingReply {
                    host: Arc::clone(&inner.host),
                    session_id: inner.session_id.clone(),
                    request_id: req.request_id,
                }) {
                    prev.fail();
                }
                // SAFETY: Executing on `asl-bt-reactor` with live `client` and `att.user_data()`.
                let sid = unsafe {
                    sys::bt_gatt_client_prepare_write(
                        client,
                        objs.prep_session_id,
                        handle,
                        offset,
                        val_ptr,
                        val_len,
                        Some(on_prep_write_cb),
                        objs.att.user_data(),
                        None,
                    )
                };
                if sid != 0 {
                    objs.prep_session_id = sid;
                } else if let Some(reply) = objs.prep_reply.take() {
                    reply.fail();
                }
            } else {
                let ctx = make_reply_ctx(inner, req.request_id);
                // SAFETY: Executing on `asl-bt-reactor` with live `client`.
                let op_id = unsafe {
                    sys::bt_gatt_client_write_value(
                        client,
                        handle,
                        val_ptr,
                        val_len,
                        Some(on_write_cb),
                        ctx,
                        Some(on_reply_ctx_destroy),
                    )
                };
                finish_or_reject(op_id, ctx);
            }
        }
        2 => {
            if let Some(stale_prep) = objs.prep_reply.take() {
                stale_prep.fail();
            }
            let prep_id = std::mem::take(&mut objs.prep_session_id);
            if prep_id == 0 || !req.execute_commit {
                if prep_id != 0 {
                    // SAFETY: `bt_gatt_client_cancel` sends `BT_ATT_OP_EXEC_WRITE_REQ(0x00)`.
                    unsafe { sys::bt_gatt_client_cancel(client, prep_id) };
                }
                inner.host.gatt_server_reply(
                    inner.session_id.clone(),
                    req.request_id,
                    0,
                    Vec::new(),
                );
                return;
            }
            let ctx = make_reply_ctx(inner, req.request_id);
            // SAFETY: Executing on `asl-bt-reactor` with live `client`.
            let op_id = unsafe {
                sys::bt_gatt_client_write_execute(
                    client,
                    prep_id,
                    Some(on_write_cb),
                    ctx,
                    Some(on_reply_ctx_destroy),
                )
            };
            finish_or_reject(op_id, ctx);
        }
        _ => inner.host.gatt_server_reply(
            inner.session_id.clone(),
            req.request_id,
            ATT_ERR_UNLIKELY,
            Vec::new(),
        ),
    }
}

fn finish_or_reject(op_id: c_uint, ctx: *mut c_void) {
    if op_id == 0 {
        // BlueZ clears `op->destroy` when returning 0, so reclaim and fail `ctx` immediately.
        // SAFETY: `ctx` was just produced by `make_reply_ctx` and not retained by BlueZ.
        unsafe { on_reply_ctx_destroy(ctx) };
    }
}

fn make_reply_ctx(inner: &GattClientInner, request_id: u32) -> *mut c_void {
    Box::into_raw(Box::new(PendingReplyCtx {
        reply: Some(PendingReply {
            host: Arc::clone(&inner.host),
            session_id: inner.session_id.clone(),
            request_id,
        }),
    }))
    .cast()
}

fn complete_reply_ctx(user_data: *mut c_void, success: bool, att_ecode: u8, value: Vec<u8>) {
    if user_data.is_null() {
        return;
    }
    // SAFETY: `user_data` points to a live `PendingReplyCtx` owned until `on_reply_ctx_destroy`.
    let ctx = unsafe { &mut *user_data.cast::<PendingReplyCtx>() };
    if let Some(reply) = ctx.reply.take() {
        reply.complete(success, att_ecode, value);
    }
}

unsafe extern "C" fn on_reply_ctx_destroy(user_data: *mut c_void) {
    if user_data.is_null() {
        return;
    }
    // SAFETY: `user_data` is a `Box<PendingReplyCtx>` transferred to BlueZ and destroyed once.
    let mut ctx = unsafe { Box::from_raw(user_data.cast::<PendingReplyCtx>()) };
    if let Some(reply) = ctx.reply.take() {
        reply.fail();
    }
}

fn sync_discovered_db(inner: &GattClientInner) {
    let Some(db_ptr) = lock_unpoison(&inner.reactor_objs)
        .as_ref()
        .map(|o| o.att.db)
    else {
        return;
    };
    // SAFETY: Executing on `asl-bt-reactor` with live `db_ptr`.
    let database = unsafe { export_gatt_db(db_ptr) };
    let host = Arc::clone(&inner.host);
    let session_id = inner.session_id.clone();
    inner.rt.spawn(async move {
        if let Err(err) = host.sync_gatt_server(session_id.clone(), database).await {
            log::warn!("bluetooth: sync_gatt_server failed for session {session_id}: {err}");
        }
    });
}

unsafe extern "C" fn on_client_ready(success: bool, att_ecode: u8, user_data: *mut c_void) {
    if !user_data.is_null() && success {
        // SAFETY: `user_data` is kept alive by `BluezAttHandle` on `asl-bt-reactor`.
        sync_discovered_db(unsafe { ref_from_raw::<GattClientInner>(user_data) });
    } else if !success {
        log::warn!("bluetooth: local gatt client discovery failed ecode={att_ecode:#x}");
    }
}

unsafe extern "C" fn on_service_changed(_start: u16, _end: u16, user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` is kept alive by `BluezAttHandle` on `asl-bt-reactor`.
        sync_discovered_db(unsafe { ref_from_raw::<GattClientInner>(user_data) });
    }
}

unsafe extern "C" fn on_raw_notify(
    _chan: *mut sys::bt_att_chan,
    _mtu: u16,
    opcode: u8,
    pdu: *const c_void,
    length: u16,
    user_data: *mut c_void,
) {
    if user_data.is_null() || pdu.is_null() || length < 2 {
        return;
    }
    // SAFETY: `user_data` is live on `asl-bt-reactor`, and `pdu` has `length >= 2` bytes.
    let inner = unsafe { ref_from_raw::<GattClientInner>(user_data) };
    // SAFETY: BlueZ guarantees `pdu` has `length` readable bytes.
    let raw = unsafe { std::slice::from_raw_parts(pdu.cast::<u8>(), usize::from(length)) };
    let remote_address = lock_unpoison(&inner.last_peer).clone();
    inner.host.gatt_server_notify(
        inner.session_id.clone(),
        remote_address,
        u32::from(u16::from_le_bytes([raw[0], raw[1]])),
        raw[2..].to_vec(),
        opcode == sys::BT_ATT_OP_HANDLE_IND as u8,
    );
}

unsafe extern "C" fn on_client_disconnect(_err: i32, user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` is kept alive by `BluezAttHandle` until teardown.
        close_client_inner(&unsafe { clone_arc_from_raw::<GattClientInner>(user_data) });
    }
}

unsafe extern "C" fn on_read_cb(
    success: bool,
    att_ecode: u8,
    value: *const u8,
    length: u16,
    user_data: *mut c_void,
) {
    let bytes = if success && length > 0 && !value.is_null() {
        // SAFETY: BlueZ guarantees `value` has `length` readable bytes.
        unsafe { std::slice::from_raw_parts(value, usize::from(length)) }.to_vec()
    } else {
        Vec::new()
    };
    complete_reply_ctx(user_data, success, att_ecode, bytes);
}

unsafe extern "C" fn on_write_cb(success: bool, att_ecode: u8, user_data: *mut c_void) {
    complete_reply_ctx(user_data, success, att_ecode, Vec::new());
}

unsafe extern "C" fn on_prep_write_cb(
    success: bool,
    _reliable_error: bool,
    att_ecode: u8,
    user_data: *mut c_void,
) {
    if user_data.is_null() {
        return;
    }
    // SAFETY: `user_data` is kept alive by `BluezAttHandle` on `asl-bt-reactor`.
    let inner = unsafe { ref_from_raw::<GattClientInner>(user_data) };
    let reply = lock_unpoison(&inner.reactor_objs)
        .as_mut()
        .and_then(|o| o.prep_reply.take());
    if let Some(r) = reply {
        r.complete(success, att_ecode, Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::atomic::AtomicU32, time::Duration};

    use asl_bluez::BluezReactor;
    use tokio::sync::mpsc;

    use crate::{stream::seqpacket_pair, tests::MockHost, types::ADDR_TYPE_LE_PUBLIC};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_inflight_read_invokes_destroy_replies_immediately_and_drops_host() {
        let (mut reactor, poster) = BluezReactor::start().expect("start reactor");
        let (sync_tx, _sync_rx) = mpsc::unbounded_channel();
        let (reply_tx, mut reply_rx) = mpsc::unbounded_channel();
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

        // Silent peer never replies to ATT PDUs, keeping the read request queued in BlueZ.
        let (host_fd, _silent_peer_fd) = seqpacket_pair().expect("seqpacket_pair");
        let bridge = GattClientBridge::start(
            &poster,
            tokio::runtime::Handle::current(),
            host,
            "s-1".to_owned(),
            host_fd,
            || {},
        )
        .expect("start gatt client bridge");

        bridge.proxy_request(NativeGattServerRequest {
            request_id: 99,
            remote_address: "AA:BB:CC:DD:EE:FF".to_owned(),
            remote_address_type: ADDR_TYPE_LE_PUBLIC,
            handle: 0x0012,
            offset: 0,
            op_kind: 0,
            value: Vec::new(),
            response_needed: true,
            prepared_write: false,
            execute_commit: false,
        });

        // Flush reactor so `bt_gatt_client_read_value` has been scheduled, then close immediately.
        poster.call_sync(|| ()).expect("flush schedule");
        bridge.close();
        drop(bridge);

        // Must immediately receive ATT_ERR_UNLIKELY (0x0E) via `on_reply_ctx_destroy` rather than
        // leaking `PendingReplyCtx` and hanging for the 30s ATT timeout.
        let reply = tokio::time::timeout(Duration::from_secs(2), reply_rx.recv())
            .await
            .expect("destroy callback should reply immediately")
            .expect("reply channel open");
        assert_eq!(reply, (99, ATT_ERR_UNLIKELY, Vec::new()));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while host_weak.strong_count() > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "PendingReplyCtx leaked Arc<dyn BluetoothHost> (strong={})",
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
