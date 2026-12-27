use std::{
    ffi::c_void,
    os::fd::RawFd,
    ptr,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use crate::{BluezReactor, format_bt_uuid, parse_bt_uuid, sys};

fn seqpacket_pair() -> (RawFd, RawFd) {
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element output array for `socketpair`.
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
            fds.as_mut_ptr(),
        )
    };
    assert_eq!(rc, 0, "socketpair failed");
    (fds[0], fds[1])
}

fn dup_above(fd: RawFd, min_fd: RawFd) -> RawFd {
    // SAFETY: `fd` is an open socket FD; `F_DUPFD_CLOEXEC` duplicates to `>= min_fd`.
    let hi = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, min_fd) };
    assert!(hi >= min_fd, "F_DUPFD_CLOEXEC failed: {hi}");
    // SAFETY: Closing original FD after successful duplication.
    unsafe { libc::close(fd) };
    hi
}

struct ServerCallbacksState {
    read_value: Mutex<Vec<u8>>,
    writes: Mutex<Vec<(u8, Vec<u8>)>>,
    write_cmd_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
}

unsafe extern "C" fn on_db_read(
    attrib: *mut sys::gatt_db_attribute,
    id: std::ffi::c_uint,
    offset: u16,
    _opcode: u8,
    _att: *mut sys::bt_att,
    user_data: *mut c_void,
) {
    // SAFETY: `user_data` is an `Arc::into_raw` pointer owned for the lifetime of the test server.
    let state = unsafe { &*user_data.cast::<ServerCallbacksState>() };
    let val = state.read_value.lock().unwrap().clone();
    let off = usize::from(offset);
    if off > val.len() {
        // SAFETY: Valid `attrib` and `id` passed by BlueZ `gatt_db`.
        unsafe {
            sys::gatt_db_attribute_read_result(
                attrib,
                id,
                sys::BT_ATT_ERROR_INVALID_OFFSET as i32,
                ptr::null(),
                0,
            );
        }
        return;
    }
    let slice = &val[off..];
    // SAFETY: Valid `attrib`, `id`, and readable `slice`.
    unsafe {
        sys::gatt_db_attribute_read_result(attrib, id, 0, slice.as_ptr(), slice.len());
    }
}

unsafe extern "C" fn on_db_write(
    attrib: *mut sys::gatt_db_attribute,
    id: std::ffi::c_uint,
    _offset: u16,
    value: *const u8,
    len: usize,
    opcode: u8,
    _att: *mut sys::bt_att,
    user_data: *mut c_void,
) {
    // SAFETY: `user_data` is a valid `ServerCallbacksState` pointer.
    let state = unsafe { &*user_data.cast::<ServerCallbacksState>() };
    let bytes = if len == 0 || value.is_null() {
        Vec::new()
    } else {
        // SAFETY: BlueZ guarantees `value` has `len` readable bytes.
        unsafe { std::slice::from_raw_parts(value, len) }.to_vec()
    };
    state.writes.lock().unwrap().push((opcode, bytes.clone()));
    if opcode == sys::BT_ATT_OP_WRITE_CMD as u8
        && let Some(tx) = state.write_cmd_tx.lock().unwrap().as_ref()
    {
        let _ = tx.send(bytes);
    }
    // SAFETY: Valid `attrib` and `id` passed by BlueZ `gatt_db`.
    unsafe {
        sys::gatt_db_attribute_write_result(attrib, id, 0);
    }
}

unsafe extern "C" fn on_client_ready(success: bool, att_ecode: u8, user_data: *mut c_void) {
    // SAFETY: `user_data` is a leaked `mpsc::Sender<(bool, u8)>`.
    let tx = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<(bool, u8)>>()) };
    let _ = tx.send((success, att_ecode));
}

unsafe extern "C" fn on_client_read(
    success: bool,
    att_ecode: u8,
    value: *const u8,
    length: u16,
    user_data: *mut c_void,
) {
    let bytes = if length == 0 || value.is_null() {
        Vec::new()
    } else {
        // SAFETY: BlueZ guarantees `value` has `length` readable bytes.
        unsafe { std::slice::from_raw_parts(value, usize::from(length)) }.to_vec()
    };
    // SAFETY: `user_data` is a leaked `mpsc::Sender<(bool, u8, Vec<u8>)>`.
    let tx = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<(bool, u8, Vec<u8>)>>()) };
    let _ = tx.send((success, att_ecode, bytes));
}

unsafe extern "C" fn on_client_write(success: bool, att_ecode: u8, user_data: *mut c_void) {
    // SAFETY: `user_data` is a leaked `mpsc::Sender<(bool, u8)>`.
    let tx = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<(bool, u8)>>()) };
    let _ = tx.send((success, att_ecode));
}

unsafe extern "C" fn on_client_notify(
    _chan: *mut sys::bt_att_chan,
    _mtu: u16,
    opcode: u8,
    pdu: *const c_void,
    length: u16,
    user_data: *mut c_void,
) {
    // SAFETY: `user_data` points to an `mpsc::Sender<(u8, u16, Vec<u8>)>` owned until cleanup.
    let tx = unsafe { &*user_data.cast::<mpsc::Sender<(u8, u16, Vec<u8>)>>() };
    if length < 2 || pdu.is_null() {
        return;
    }
    // SAFETY: `pdu` has `length >= 2` readable bytes.
    let raw = unsafe { std::slice::from_raw_parts(pdu.cast::<u8>(), usize::from(length)) };
    let handle = u16::from_le_bytes([raw[0], raw[1]]);
    let _ = tx.send((opcode, handle, raw[2..].to_vec()));
}

#[derive(Default)]
struct DiscoveredHandles {
    services: Vec<(u16, u16, String)>,
    chars: Vec<(u16, u16, u8, String)>,
}

unsafe extern "C" fn collect_char(attrib: *mut sys::gatt_db_attribute, user_data: *mut c_void) {
    // SAFETY: `user_data` points to `DiscoveredHandles` on the reactor stack.
    let out = unsafe { &mut *user_data.cast::<DiscoveredHandles>() };
    let (mut decl_h, mut val_h, mut props) = (0u16, 0u16, 0u8);
    // SAFETY: All-zero `bt_uuid_t` is valid before `gatt_db_attribute_get_*` fills it.
    let mut uuid: sys::bt_uuid_t = unsafe { std::mem::zeroed() };
    // SAFETY: Valid `attrib` and aligned out-pointers.
    let ok = unsafe {
        sys::gatt_db_attribute_get_char_data(
            attrib,
            &raw mut decl_h,
            &raw mut val_h,
            &raw mut props,
            ptr::null_mut(),
            &raw mut uuid,
        )
    };
    if ok {
        out.chars
            .push((decl_h, val_h, props, format_bt_uuid(&uuid)));
    }
}

unsafe extern "C" fn collect_service(attrib: *mut sys::gatt_db_attribute, user_data: *mut c_void) {
    // SAFETY: `user_data` points to `DiscoveredHandles` on the reactor stack.
    let out = unsafe { &mut *user_data.cast::<DiscoveredHandles>() };
    let (mut start_h, mut end_h, mut primary) = (0u16, 0u16, false);
    // SAFETY: All-zero `bt_uuid_t` is valid before `gatt_db_attribute_get_*` fills it.
    let mut uuid: sys::bt_uuid_t = unsafe { std::mem::zeroed() };
    // SAFETY: Valid `attrib` and aligned out-pointers.
    let ok = unsafe {
        sys::gatt_db_attribute_get_service_data(
            attrib,
            &raw mut start_h,
            &raw mut end_h,
            &raw mut primary,
            &raw mut uuid,
        )
    };
    if ok {
        out.services.push((start_h, end_h, format_bt_uuid(&uuid)));
        // SAFETY: Valid service attribute.
        unsafe { sys::gatt_db_service_foreach_char(attrib, Some(collect_char), user_data) };
    }
}

#[test]
fn uuid_round_trip_and_base_normalization() {
    let u16_norm = parse_bt_uuid("0000180f-0000-1000-8000-00805f9b34fb").unwrap();
    assert_eq!(u16_norm.type_, sys::BT_UUID16);
    assert_eq!(
        format_bt_uuid(&u16_norm),
        "0000180f-0000-1000-8000-00805f9b34fb"
    );

    let custom = parse_bt_uuid("12345678-9abc-def0-1234-56789abcdef0").unwrap();
    assert_eq!(custom.type_, sys::BT_UUID128);
    assert_eq!(
        format_bt_uuid(&custom),
        "12345678-9abc-def0-1234-56789abcdef0"
    );

    let short = parse_bt_uuid("180f").unwrap();
    // SAFETY: Both UUIDs are initialized `bt_uuid_t` values.
    assert_eq!(
        unsafe { sys::bt_uuid_cmp(&raw const u16_norm, &raw const short) },
        0
    );
}

#[test]
fn gatt_server_and_client_work_over_high_fd_seqpacket_with_sparse_handles() {
    let (mut reactor, poster) = BluezReactor::start().expect("start reactor");

    // Deliberately relocate both FDs above 200 to prove the stock BlueZ 128-FD cap is gone.
    let (raw_a, raw_b) = seqpacket_pair();
    let srv_fd = dup_above(raw_a, 200);
    let cli_fd = dup_above(raw_b, 210);

    let (write_cmd_tx, write_cmd_rx) = mpsc::channel();
    let srv_state = Arc::new(ServerCallbacksState {
        read_value: Mutex::new((0u8..80u8).collect()),
        writes: Mutex::new(Vec::new()),
        write_cmd_tx: Mutex::new(Some(write_cmd_tx)),
    });
    let (ready_tx, ready_rx) = mpsc::channel::<(bool, u8)>();
    let (nfy_tx, nfy_rx) = mpsc::channel::<(u8, u16, Vec<u8>)>();
    let srv_state_for_reactor = Arc::clone(&srv_state);

    struct ReactorHandles {
        srv_att: usize,
        srv_db: usize,
        server: usize,
        cli_att: usize,
        cli_db: usize,
        client: usize,
        srv_state_raw: usize,
        nfy_tx_raw: usize,
    }

    let handles = poster
        .call_sync(move || {
            let srv_state_raw = Arc::into_raw(srv_state_for_reactor);
            let nfy_tx_raw = Box::into_raw(Box::new(nfy_tx));
            let svc_uuid = parse_bt_uuid("0000180f-0000-1000-8000-00805f9b34fb").unwrap();
            let ch_uuid = parse_bt_uuid("00002a19-0000-1000-8000-00805f9b34fb").unwrap();
            let cccd_uuid = parse_bt_uuid("2902").unwrap();

            // SAFETY: Executing exclusively on the `asl-bt-reactor` thread.
            unsafe {
                let srv_db = sys::gatt_db_new();
                assert!(!srv_db.is_null());
                // Explicit sparse handles: service at 0x0010..=0x0019, char decl 0x0011,
                // char value 0x0015 (gap!), CCCD 0x0018.
                let svc =
                    sys::gatt_db_insert_service(srv_db, 0x0010, &raw const svc_uuid, true, 10);
                assert!(!svc.is_null());
                let perms = sys::BT_ATT_PERM_READ | sys::BT_ATT_PERM_WRITE;
                let props = (sys::BT_GATT_CHRC_PROP_READ
                    | sys::BT_GATT_CHRC_PROP_WRITE
                    | sys::BT_GATT_CHRC_PROP_WRITE_WITHOUT_RESP
                    | sys::BT_GATT_CHRC_PROP_NOTIFY) as u8;
                let ch = sys::gatt_db_service_insert_characteristic(
                    svc,
                    0x0011,
                    0x0015,
                    &raw const ch_uuid,
                    perms,
                    props,
                    Some(on_db_read),
                    Some(on_db_write),
                    srv_state_raw.cast_mut().cast(),
                );
                assert!(!ch.is_null());
                let cccd = sys::gatt_db_service_insert_descriptor(
                    svc,
                    0x0018,
                    &raw const cccd_uuid,
                    perms,
                    Some(on_db_read),
                    Some(on_db_write),
                    srv_state_raw.cast_mut().cast(),
                );
                assert!(!cccd.is_null());
                assert!(sys::gatt_db_service_set_active(svc, true));

                let srv_att = sys::bt_att_new(srv_fd, true);
                assert!(!srv_att.is_null(), "bt_att_new failed on high FD {srv_fd}");
                sys::bt_att_set_close_on_unref(srv_att, true);
                let server = sys::bt_gatt_server_new(srv_db, srv_att, 517, 0);
                assert!(!server.is_null());
                sys::bt_gatt_server_set_permissions(server, false);

                let cli_db = sys::gatt_db_new();
                let cli_att = sys::bt_att_new(cli_fd, true);
                assert!(!cli_att.is_null(), "bt_att_new failed on high FD {cli_fd}");
                sys::bt_att_set_close_on_unref(cli_att, true);
                sys::bt_att_register(
                    cli_att,
                    sys::BT_ATT_OP_HANDLE_NFY as u8,
                    Some(on_client_notify),
                    nfy_tx_raw.cast(),
                    None,
                );
                let client = sys::bt_gatt_client_new(cli_db, cli_att, 517, 0);
                assert!(!client.is_null());
                sys::bt_gatt_client_ready_register(
                    client,
                    Some(on_client_ready),
                    Box::into_raw(Box::new(ready_tx)).cast(),
                    None,
                );

                ReactorHandles {
                    srv_att: srv_att as usize,
                    srv_db: srv_db as usize,
                    server: server as usize,
                    cli_att: cli_att as usize,
                    cli_db: cli_db as usize,
                    client: client as usize,
                    srv_state_raw: srv_state_raw as usize,
                    nfy_tx_raw: nfy_tx_raw as usize,
                }
            }
        })
        .expect("setup on reactor");

    let (ready_ok, ready_ecode) = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("gatt client ready timeout");
    assert!(ready_ok, "gatt client discovery failed ecode={ready_ecode}");

    // Verify discovered sparse handles and negotiated MTU 517.
    let cli_db_ptr = handles.cli_db;
    let client_ptr = handles.client;
    let (mtu, discovered) = poster
        .call_sync(move || {
            let mut out = DiscoveredHandles::default();
            // SAFETY: Executing on reactor thread with live `cli_db` and `client`.
            let mtu = unsafe {
                sys::gatt_db_foreach_service(
                    cli_db_ptr as *mut sys::gatt_db,
                    ptr::null(),
                    Some(collect_service),
                    (&raw mut out).cast(),
                );
                sys::bt_gatt_client_get_mtu(client_ptr as *mut sys::bt_gatt_client)
            };
            (mtu, out)
        })
        .expect("inspect discovered db");

    assert_eq!(mtu, 517);
    assert_eq!(discovered.services.len(), 1);
    assert_eq!(discovered.services[0].0, 0x0010);
    assert_eq!(discovered.chars.len(), 1);
    assert_eq!(discovered.chars[0].0, 0x0011);
    assert_eq!(discovered.chars[0].1, 0x0015);

    // Test Read (80 bytes) + WriteReq + WriteCmd + Notification.
    let (read_tx, read_rx) = mpsc::channel::<(bool, u8, Vec<u8>)>();
    poster
        .post(move || {
            // SAFETY: Reactor thread owns `client_ptr`.
            unsafe {
                sys::bt_gatt_client_read_value(
                    client_ptr as *mut sys::bt_gatt_client,
                    0x0015,
                    Some(on_client_read),
                    Box::into_raw(Box::new(read_tx)).cast(),
                    None,
                );
            }
        })
        .unwrap();
    let (ok, ecode, data) = read_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(ok && ecode == 0, "read failed ecode={ecode}");
    assert_eq!(data, (0u8..80u8).collect::<Vec<u8>>());

    let (wr_tx, wr_rx) = mpsc::channel::<(bool, u8)>();
    poster
        .post(move || {
            let payload = [0xAAu8, 0xBB, 0xCC];
            // SAFETY: Reactor thread owns `client_ptr`.
            unsafe {
                sys::bt_gatt_client_write_value(
                    client_ptr as *mut sys::bt_gatt_client,
                    0x0015,
                    payload.as_ptr(),
                    payload.len() as u16,
                    Some(on_client_write),
                    Box::into_raw(Box::new(wr_tx)).cast(),
                    None,
                );
            }
        })
        .unwrap();
    let (ok, ecode) = wr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(ok && ecode == 0, "write req failed ecode={ecode}");

    poster
        .post(move || {
            let payload = [0x11u8, 0x22];
            // SAFETY: Reactor thread owns `client_ptr`.
            unsafe {
                sys::bt_gatt_client_write_without_response(
                    client_ptr as *mut sys::bt_gatt_client,
                    0x0015,
                    false,
                    payload.as_ptr(),
                    payload.len() as u16,
                );
            }
        })
        .unwrap();
    let cmd_bytes = write_cmd_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(cmd_bytes, vec![0x11, 0x22]);

    let server_ptr = handles.server;
    poster
        .post(move || {
            let payload = [0xDEu8, 0xAD, 0xBE, 0xEF];
            // SAFETY: Reactor thread owns `server_ptr`.
            unsafe {
                assert!(sys::bt_gatt_server_send_notification(
                    server_ptr as *mut sys::bt_gatt_server,
                    0x0015,
                    payload.as_ptr(),
                    payload.len() as u16,
                    false,
                ));
            }
        })
        .unwrap();
    let (nfy_op, nfy_hdl, nfy_data) = nfy_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(nfy_op, sys::BT_ATT_OP_HANDLE_NFY as u8);
    assert_eq!(nfy_hdl, 0x0015);
    assert_eq!(nfy_data, vec![0xDE, 0xAD, 0xBE, 0xEF]);

    // Tear down all BlueZ C objects cleanly on the reactor thread before stopping.
    poster
        .call_sync(move || {
            // SAFETY: Executing on reactor thread; balances all `*_new` allocations.
            unsafe {
                sys::bt_gatt_client_unref(handles.client as *mut sys::bt_gatt_client);
                sys::bt_att_unref(handles.cli_att as *mut sys::bt_att);
                sys::gatt_db_unref(handles.cli_db as *mut sys::gatt_db);
                sys::bt_gatt_server_unref(handles.server as *mut sys::bt_gatt_server);
                sys::bt_att_unref(handles.srv_att as *mut sys::bt_att);
                sys::gatt_db_unref(handles.srv_db as *mut sys::gatt_db);
                drop(Box::from_raw(
                    handles.nfy_tx_raw as *mut mpsc::Sender<(u8, u16, Vec<u8>)>,
                ));
                drop(Arc::from_raw(
                    handles.srv_state_raw as *const ServerCallbacksState,
                ));
            }
        })
        .unwrap();

    reactor.stop();
}

#[test]
fn att_unregister_closes_fd_and_concurrent_post_stop_races_cleanly() {
    // Repeatedly create and destroy `bt_att` handles outside `dispatch_io` (where `g_ios` holds
    // the sole `shared_ptr<io>`) and race `post()` against `stop()` across multiple threads.
    for _ in 0..8 {
        let (mut reactor, poster) = BluezReactor::start().expect("start reactor");

        let (raw_a, raw_b) = seqpacket_pair();
        poster
            .call_sync(move || {
                // SAFETY: Executing on `asl-bt-reactor` with owned `raw_a`.
                unsafe {
                    let att = sys::bt_att_new(raw_a, true);
                    assert!(!att.is_null());
                    sys::bt_att_set_close_on_unref(att, true);
                    sys::bt_att_unref(att);
                }
            })
            .expect("create and destroy bt_att on reactor");

        // Verify `raw_a` was closed during `io_unregister` (peer `raw_b` observes EOF).
        let mut buf = [0u8; 8];
        // SAFETY: `raw_b` is a valid non-blocking socket FD.
        let r = unsafe { libc::recv(raw_b, buf.as_mut_ptr().cast(), buf.len(), 0) };
        assert_eq!(r, 0, "expected peer EOF after bt_att_unref closed raw_a");
        // SAFETY: Closing remaining test socket FD.
        unsafe { libc::close(raw_b) };

        let spammer = std::thread::spawn(move || {
            for _ in 0..200 {
                if poster.post(|| {}).is_err() {
                    break;
                }
            }
        });
        reactor.stop();
        spammer.join().expect("join spammer");
    }
}

#[test]
fn stale_poster_from_stopped_reactor_cannot_post_to_restarted_reactor() {
    let (mut reactor1, stale_poster) = BluezReactor::start().expect("start reactor 1");
    reactor1.stop();

    let (mut reactor2, live_poster) = BluezReactor::start().expect("start reactor 2");
    assert!(matches!(
        stale_poster.post(|| panic!("stale poster must not run on reactor 2")),
        Err(crate::BluezError::ReactorStopped)
    ));
    assert_eq!(live_poster.call_sync(|| 7).expect("live poster"), 7);
    reactor2.stop();
}
