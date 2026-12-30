use std::{ffi::c_void, os::fd::RawFd, ptr, sync::mpsc, time::Duration};

use crate::{BluezError, BluezReactor, format_bt_uuid, parse_bt_uuid, sys};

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

unsafe extern "C" fn on_att_pdu(
    _chan: *mut sys::bt_att_chan,
    _mtu: u16,
    opcode: u8,
    pdu: *const c_void,
    length: u16,
    user_data: *mut c_void,
) {
    // SAFETY: `user_data` points to an `mpsc::Sender<(u8, Vec<u8>)>` owned until reactor cleanup.
    let tx = unsafe { &*user_data.cast::<mpsc::Sender<(u8, Vec<u8>)>>() };
    let bytes = if length == 0 || pdu.is_null() {
        Vec::new()
    } else {
        // SAFETY: BlueZ guarantees `pdu` has `length` readable bytes.
        unsafe { std::slice::from_raw_parts(pdu.cast::<u8>(), usize::from(length)) }.to_vec()
    };
    let _ = tx.send((opcode, bytes));
}

#[test]
fn uuid_round_trip_and_base_normalization() {
    let u16_norm = parse_bt_uuid("0000180f-0000-1000-8000-00805f9b34fb").unwrap();
    assert_eq!(u16_norm.type_, sys::BT_UUID16);
    assert_eq!(
        format_bt_uuid(&u16_norm),
        "0000180f-0000-1000-8000-00805f9b34fb"
    );

    let u32_val = parse_bt_uuid("0000180f").unwrap();
    assert_eq!(u32_val.type_, sys::BT_UUID32);
    assert_eq!(
        format_bt_uuid(&u32_val),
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

    assert!(matches!(
        parse_bt_uuid("not-a-uuid"),
        Err(BluezError::InvalidUuid(_))
    ));
}

#[test]
fn gatt_db_preserves_sparse_attribute_handles() {
    let svc_uuid = parse_bt_uuid("0000180f-0000-1000-8000-00805f9b34fb").unwrap();
    let ch_uuid = parse_bt_uuid("00002a19-0000-1000-8000-00805f9b34fb").unwrap();
    let cccd_uuid = parse_bt_uuid("2902").unwrap();

    // SAFETY: Pure in-memory BlueZ `gatt_db` FFI calls with valid UUID pointers.
    unsafe {
        let db = sys::gatt_db_new();
        assert!(!db.is_null());
        let svc = sys::gatt_db_insert_service(db, 0x0010, &raw const svc_uuid, true, 10);
        assert!(!svc.is_null());
        assert_eq!(sys::gatt_db_attribute_get_handle(svc), 0x0010);

        let perms = sys::BT_ATT_PERM_READ | sys::BT_ATT_PERM_WRITE;
        let props = (sys::BT_GATT_CHRC_PROP_READ | sys::BT_GATT_CHRC_PROP_NOTIFY) as u8;
        let ch = sys::gatt_db_service_insert_characteristic(
            svc,
            0x0011,
            0x0015,
            &raw const ch_uuid,
            perms,
            props,
            None,
            None,
            ptr::null_mut(),
        );
        assert!(!ch.is_null());
        assert_eq!(sys::gatt_db_attribute_get_handle(ch), 0x0015);

        let cccd = sys::gatt_db_service_insert_descriptor(
            svc,
            0x0018,
            &raw const cccd_uuid,
            perms,
            None,
            None,
            ptr::null_mut(),
        );
        assert!(!cccd.is_null());
        assert_eq!(sys::gatt_db_attribute_get_handle(cccd), 0x0018);
        assert!(sys::gatt_db_service_set_active(svc, true));

        sys::gatt_db_unref(db);
    }
}

#[test]
fn high_fd_att_dispatches_over_seqpacket_on_reactor() {
    let (mut reactor, poster) = BluezReactor::start().expect("start reactor");

    // Deliberately relocate both FDs above 200 to prove the stock BlueZ 128-FD cap is gone.
    let (raw_a, raw_b) = seqpacket_pair();
    let tx_fd = dup_above(raw_a, 200);
    let rx_fd = dup_above(raw_b, 210);

    let (pdu_tx, pdu_rx) = mpsc::channel::<(u8, Vec<u8>)>();

    let (tx_att_ptr, rx_att_ptr, pdu_tx_ptr) = poster
        .call_sync(move || {
            let pdu_tx_raw = Box::into_raw(Box::new(pdu_tx));
            // SAFETY: Executing exclusively on the `asl-bt-reactor` thread with owned FDs.
            unsafe {
                let tx_att = sys::bt_att_new(tx_fd, true);
                assert!(!tx_att.is_null(), "bt_att_new failed on high FD {tx_fd}");
                sys::bt_att_set_close_on_unref(tx_att, true);

                let rx_att = sys::bt_att_new(rx_fd, true);
                assert!(!rx_att.is_null(), "bt_att_new failed on high FD {rx_fd}");
                sys::bt_att_set_close_on_unref(rx_att, true);
                assert_ne!(
                    sys::bt_att_register(
                        rx_att,
                        sys::BT_ATT_OP_HANDLE_NFY as u8,
                        Some(on_att_pdu),
                        pdu_tx_raw.cast(),
                        None,
                    ),
                    0
                );

                // Handle (0x0015 LE) + notification payload sent via reactor epoll write/read.
                let payload = [0x15u8, 0x00, 0xDE, 0xAD, 0xBE, 0xEF];
                assert_ne!(
                    sys::bt_att_send(
                        tx_att,
                        sys::BT_ATT_OP_HANDLE_NFY as u8,
                        payload.as_ptr().cast(),
                        payload.len() as u16,
                        None,
                        ptr::null_mut(),
                        None,
                    ),
                    0
                );

                (tx_att as usize, rx_att as usize, pdu_tx_raw as usize)
            }
        })
        .expect("setup att pair on reactor");

    let (opcode, data) = pdu_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reactor ATT PDU delivery timeout");
    assert_eq!(opcode, sys::BT_ATT_OP_HANDLE_NFY as u8);
    assert_eq!(data, vec![0x15, 0x00, 0xDE, 0xAD, 0xBE, 0xEF]);

    poster
        .call_sync(move || {
            // SAFETY: Executing on reactor thread; balances `bt_att_new` and `Box::into_raw`.
            unsafe {
                sys::bt_att_unref(tx_att_ptr as *mut sys::bt_att);
                sys::bt_att_unref(rx_att_ptr as *mut sys::bt_att);
                drop(Box::from_raw(
                    pdu_tx_ptr as *mut mpsc::Sender<(u8, Vec<u8>)>,
                ));
            }
        })
        .expect("cleanup att pair on reactor");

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
        Err(BluezError::ReactorStopped)
    ));
    assert_eq!(live_poster.call_sync(|| 7).expect("live poster"), 7);
    reactor2.stop();
}
