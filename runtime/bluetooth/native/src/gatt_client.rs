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

struct PendingReplyCtx {
    host: Arc<dyn BluetoothHost>,
    session_id: String,
    request_id: u32,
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
        if self
            .inner
            .poster
            .post(move || dispatch_server_request(&inner, &req))
            .is_err()
        {
            log::warn!("bluetooth: failed to post gatt server request to reactor");
        }
    }

    pub fn close(&self) {
        close_client_inner(&self.inner);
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
        if let Some(objs) = lock_unpoison(&teardown.reactor_objs).take() {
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
            let op_id = unsafe {
                if offset == 0 {
                    sys::bt_gatt_client_read_value(client, handle, Some(on_read_cb), ctx, None)
                } else {
                    sys::bt_gatt_client_read_long_value(
                        client,
                        handle,
                        offset,
                        Some(on_read_cb),
                        ctx,
                        None,
                    )
                }
            };
            finish_or_reject(inner, req.request_id, op_id, ctx);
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
            let ctx = make_reply_ctx(inner, req.request_id);
            let op_id = if req.prepared_write {
                // SAFETY: Executing on `asl-bt-reactor` with live `client`.
                let sid = unsafe {
                    sys::bt_gatt_client_prepare_write(
                        client,
                        objs.prep_session_id,
                        handle,
                        offset,
                        val_ptr,
                        val_len,
                        Some(on_prep_write_cb),
                        ctx,
                        None,
                    )
                };
                if sid != 0 {
                    objs.prep_session_id = sid;
                }
                sid
            } else {
                // SAFETY: Executing on `asl-bt-reactor` with live `client`.
                unsafe {
                    sys::bt_gatt_client_write_value(
                        client,
                        handle,
                        val_ptr,
                        val_len,
                        Some(on_write_cb),
                        ctx,
                        None,
                    )
                }
            };
            finish_or_reject(inner, req.request_id, op_id, ctx);
        }
        2 => {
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
                sys::bt_gatt_client_write_execute(client, prep_id, Some(on_write_cb), ctx, None)
            };
            finish_or_reject(inner, req.request_id, op_id, ctx);
        }
        _ => inner.host.gatt_server_reply(
            inner.session_id.clone(),
            req.request_id,
            ATT_ERR_UNLIKELY,
            Vec::new(),
        ),
    }
}

fn finish_or_reject(inner: &GattClientInner, request_id: u32, op_id: c_uint, ctx: *mut c_void) {
    if op_id == 0 {
        // SAFETY: BlueZ rejected scheduling, so `ctx` was never taken.
        unsafe { drop(Box::from_raw(ctx.cast::<PendingReplyCtx>())) };
        inner.host.gatt_server_reply(
            inner.session_id.clone(),
            request_id,
            ATT_ERR_UNLIKELY,
            Vec::new(),
        );
    }
}

fn make_reply_ctx(inner: &GattClientInner, request_id: u32) -> *mut c_void {
    Box::into_raw(Box::new(PendingReplyCtx {
        host: Arc::clone(&inner.host),
        session_id: inner.session_id.clone(),
        request_id,
    }))
    .cast()
}

fn complete_reply_ctx(user_data: *mut c_void, success: bool, att_ecode: u8, value: Vec<u8>) {
    // SAFETY: `user_data` is a leaked `Box<PendingReplyCtx>`.
    let ctx = unsafe { Box::from_raw(user_data.cast::<PendingReplyCtx>()) };
    let status = if success {
        0
    } else if att_ecode != 0 {
        u32::from(att_ecode)
    } else {
        ATT_ERR_UNLIKELY
    };
    ctx.host
        .gatt_server_reply(ctx.session_id, ctx.request_id, status, value);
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
        let _ = host.sync_gatt_server(session_id, database).await;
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
    complete_reply_ctx(user_data, success, att_ecode, Vec::new());
}
