use std::{
    collections::HashMap,
    future::poll_fn,
    os::fd::OwnedFd,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use futures_core::Stream;
use tokio::sync::mpsc;
use zbus::{MessageStream, connection::AuthMechanism};

use crate::{
    dbus_iface::BluetoothProxy,
    mgmt::{
        HCI_DEV_NONE, MGMT_ADV_FLAG_CONNECTABLE, MGMT_EV_CMD_COMPLETE, MGMT_EV_DEVICE_FOUND,
        MGMT_OP_ADD_ADVERTISING, MGMT_OP_DISCONNECT, MGMT_OP_READ_INDEX_LIST, MGMT_OP_READ_INFO,
        MGMT_OP_READ_VERSION, MGMT_OP_START_DISCOVERY,
    },
    server::BluetoothServer,
    tests::{MockHost, mgmt_cmd, powered_adapter, recv_pkt, recv_pkt_async, send_pkt, temp_sock},
    types::{
        ADAPTER_FLAG_AVAILABLE, ADAPTER_FLAG_LE_SUPPORTED, ADAPTER_FLAG_PERMISSION_GRANTED,
        ADAPTER_FLAG_POWERED, ADDR_TYPE_BREDR, ADDR_TYPE_LE_PUBLIC, BluetoothHost,
        NativeDeviceFound, NativeGattServerRequest,
    },
};

async fn next_msg(stream: &mut MessageStream) -> zbus::Message {
    tokio::time::timeout(
        Duration::from_secs(5),
        poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)),
    )
    .await
    .expect("dbus signal timeout")
    .expect("dbus stream ended")
    .expect("dbus message err")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_to_end_p2p_dbus_mgmt_sdp_gatt_stream_and_teardown() {
    let sock_path = temp_sock("p2p-e2e");
    let (sync_tx, mut sync_rx) = mpsc::unbounded_channel();
    let (reply_tx, mut reply_rx) = mpsc::unbounded_channel();
    let (release_tx, mut release_rx) = mpsc::unbounded_channel();
    let host = Arc::new(MockHost {
        active_sessions: AtomicU32::new(0),
        gatt_vals: Mutex::new(HashMap::from([(0x0015, (0u8..48u8).collect())])),
        gatt_op_log: Mutex::new(Vec::new()),
        adv_seen: Mutex::new(None),
        last_session_id: Mutex::new(String::new()),
        sync_tx,
        reply_tx,
        release_tx,
    });
    let host_dyn: Arc<dyn BluetoothHost> = Arc::clone(&host) as Arc<dyn BluetoothHost>;
    let srv = BluetoothServer::start(
        sock_path.clone(),
        powered_adapter(),
        host_dyn,
        &tokio::runtime::Handle::current(),
    )
    .expect("start server");

    // 1. P2P D-Bus client handshake with SASL EXTERNAL.
    let std_stream = std::os::unix::net::UnixStream::connect(&sock_path).expect("connect");
    let conn = zbus::connection::Builder::unix_stream(std_stream)
        .p2p()
        .auth_mechanism(AuthMechanism::External)
        .build()
        .await
        .expect("p2p client build");
    let mut signals = MessageStream::from(&conn);
    let proxy = BluetoothProxy::new(&conn).await.expect("BluetoothProxy");

    // GetAdapterInfo & HciDevCtl via auto-generated zbus proxy.
    let (bd, flags, conn_cnt) = proxy.get_adapter_info().await.expect("GetAdapterInfo");
    assert_eq!(bd.len(), 6);
    assert_eq!(
        flags,
        ADAPTER_FLAG_AVAILABLE
            | ADAPTER_FLAG_POWERED
            | ADAPTER_FLAG_PERMISSION_GRANTED
            | ADAPTER_FLAG_LE_SUPPORTED
    );
    assert_eq!(conn_cnt, 0);
    assert_eq!(host.active_sessions.load(Ordering::SeqCst), 1);

    proxy.hci_dev_ctl(1).await.expect("HciDevCtl UP");
    let err = proxy.hci_dev_ctl(2).await.unwrap_err();
    assert_eq!(
        err.errno(),
        asl_dbus::Errno::ERFKILL,
        "unexpected err: {err}"
    );

    // 2. OpenMgmt -> SCM_RIGHTS SOCK_SEQPACKET FD + MGMT + scan storm isolation.
    let mgmt_zfd = proxy.open_mgmt().await.expect("OpenMgmt");
    let mgmt = Arc::new(OwnedFd::from(mgmt_zfd));

    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_READ_VERSION, HCI_DEV_NONE, &[]));
    let ver = recv_pkt_async(Arc::clone(&mgmt)).await;
    assert_eq!(u16::from_le_bytes([ver[0], ver[1]]), MGMT_EV_CMD_COMPLETE);
    assert_eq!((ver[9], u16::from_le_bytes([ver[10], ver[11]])), (1, 19));

    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_READ_INDEX_LIST, HCI_DEV_NONE, &[]));
    let idx = recv_pkt_async(Arc::clone(&mgmt)).await;
    assert_eq!(u16::from_le_bytes([idx[9], idx[10]]), 1);

    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_READ_INFO, 0, &[]));
    let info = recv_pkt_async(Arc::clone(&mgmt)).await;
    assert_eq!(u16::from_le_bytes([info[6], info[7]]), MGMT_OP_READ_INFO);

    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_START_DISCOVERY, 0, &[0x07]));
    for _ in 0..2 {
        let _ = recv_pkt_async(Arc::clone(&mgmt)).await;
    }
    for i in 0..1000u32 {
        srv.push_device_found(
            "",
            &NativeDeviceFound {
                address: format!("AA:BB:CC:DD:{:02X}:{:02X}", (i >> 8) & 0xFF, i & 0xFF),
                address_type: ADDR_TYPE_LE_PUBLIC,
                rssi: -60,
                flags: 0,
                eir_data: vec![0x02, 0x01, 0x06],
                connectable: true,
            },
        );
    }
    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_READ_VERSION, HCI_DEV_NONE, &[]));
    let mut saw_critical = false;
    for _ in 0..1200 {
        let ev = recv_pkt_async(Arc::clone(&mgmt)).await;
        let code = u16::from_le_bytes([ev[0], ev[1]]);
        if code == MGMT_EV_CMD_COMPLETE {
            saw_critical = true;
            break;
        }
        assert_eq!(code, MGMT_EV_DEVICE_FOUND);
    }
    assert!(saw_critical, "critical MGMT reply lost under scan storm");

    // 3. SDP over Connect(L2CAP, psm=1).
    let (sdp_zfd, _, _, _) = proxy
        .connect(0, vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60], 0, 1, 0, 0, 1)
        .await
        .expect("SDP Connect");
    let sdp_fd = Arc::new(OwnedFd::from(sdp_zfd));
    send_pkt(
        &sdp_fd,
        &[
            0x06, 0x00, 0x01, 0x00, 0x0F, 0x35, 0x03, 0x19, 0x10, 0x02, 0x01, 0x00, 0x35, 0x05,
            0x0A, 0x00, 0x00, 0xFF, 0xFF, 0x00,
        ],
    );
    let sdp_rsp = recv_pkt_async(Arc::clone(&sdp_fd)).await;
    assert_eq!(sdp_rsp[0], 0x07);
    assert!(sdp_rsp.windows(2).any(|w| w == [0x11, 0x01]));
    drop(sdp_fd);

    // 4. GATT Client (BlueZ bt_gatt_server) over Connect(L2CAP, cid=4) + WriteCmd barrier + Notify.
    let (gatt_zfd, mtu, _, _) = proxy
        .connect(
            0,
            vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF],
            ADDR_TYPE_LE_PUBLIC,
            0,
            4,
            0,
            1,
        )
        .await
        .expect("GATT Connect");
    assert_eq!(mtu, 247);
    let gatt_fd = Arc::new(OwnedFd::from(gatt_zfd));

    let conns = proxy.get_conn_list().await.expect("GetConnList");
    assert_eq!(conns.len(), 1);

    send_pkt(&gatt_fd, &[0x02, 0x00, 0x02]);
    assert_eq!(
        recv_pkt_async(Arc::clone(&gatt_fd)).await,
        vec![0x03, 247, 0]
    );
    send_pkt(&gatt_fd, &[0x52, 0x15, 0x00, 0x01, 0x02]);
    send_pkt(&gatt_fd, &[0x52, 0x15, 0x00, 0x03, 0x04]);
    send_pkt(&gatt_fd, &[0x0A, 0x15, 0x00]);
    assert_eq!(
        recv_pkt_async(Arc::clone(&gatt_fd)).await,
        vec![0x0B, 0x03, 0x04]
    );
    assert_eq!(
        *host.gatt_op_log.lock().unwrap(),
        vec!["wcmd:0x15:[1, 2]", "wcmd:0x15:[3, 4]", "read:0x15"]
    );

    send_pkt(&gatt_fd, &[0x12, 0x18, 0x00, 0x01, 0x00]);
    assert_eq!(recv_pkt_async(Arc::clone(&gatt_fd)).await, vec![0x13]);
    let sid_str = host.last_session_id.lock().unwrap().clone();
    srv.push_gatt_notification(&sid_str, "conn-1", 0x0015, vec![0xDE, 0xAD], false);
    assert_eq!(
        recv_pkt_async(Arc::clone(&gatt_fd)).await,
        vec![0x1B, 0x15, 0x00, 0xDE, 0xAD]
    );
    drop(gatt_fd);

    // 5. Local GATT Server introspection via Listen(cid=4) -> Incoming signal -> Accept(token).
    let (lid, _) = proxy.listen(0, 0, 4, 0, 1).await.expect("Listen CID=4");

    let mut adv_params = vec![1];
    adv_params.extend_from_slice(&MGMT_ADV_FLAG_CONNECTABLE.to_le_bytes());
    adv_params.extend_from_slice(&[0, 0, 0, 0, 4, 0, 0x03, 0x03, 0x0D, 0x18]);
    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_ADD_ADVERTISING, 0, &adv_params));

    let inc_msg = loop {
        let m = next_msg(&mut signals).await;
        if m.header()
            .member()
            .is_some_and(|n| n.as_str() == "Incoming")
        {
            break m;
        }
    };
    let (sig_lid, token, _, _, sig_mtu): (u64, u64, Vec<u8>, u8, u16) =
        inc_msg.body().deserialize().unwrap();
    assert_eq!((sig_lid, sig_mtu), (lid, 517));

    let (acc_zfd, _, _, _) = proxy.accept(token).await.expect("Accept local ATT");
    let acc_fd = Arc::new(OwnedFd::from(acc_zfd));
    let guest_att = Arc::clone(&acc_fd);
    let guest_att_task = tokio::task::spawn_blocking(move || {
        loop {
            let pdu = recv_pkt(&guest_att);
            if pdu.is_empty() {
                break;
            }
            let rsp: Vec<u8> = match pdu[0] {
                0x02 => vec![0x03, 0x05, 0x02],
                0x10 if u16::from_le_bytes([pdu[5], pdu[6]]) == 0x2800
                    && u16::from_le_bytes([pdu[1], pdu[2]]) == 1 =>
                {
                    vec![
                        0x11, 6, 0x01, 0x00, 0x03, 0x00, 0x00, 0x18, 0x10, 0x00, 0x13, 0x00, 0x0D,
                        0x18,
                    ]
                }
                0x08 if u16::from_le_bytes([pdu[5], pdu[6]]) == 0x2803
                    && u16::from_le_bytes([pdu[1], pdu[2]]) <= 0x0011
                    && u16::from_le_bytes([pdu[3], pdu[4]]) >= 0x0011 =>
                {
                    vec![0x09, 7, 0x11, 0x00, 0x0A, 0x12, 0x00, 0x37, 0x2A]
                }
                0x0A => vec![0x0B, 0x55, 0x66],
                0x12 => vec![0x13],
                op => vec![0x01, op, pdu[1], pdu[2], 0x0A],
            };
            send_pkt(&guest_att, &rsp);
        }
    });

    let synced_db = tokio::time::timeout(Duration::from_secs(5), sync_rx.recv())
        .await
        .expect("SyncGattServer timeout")
        .unwrap();
    assert_eq!(synced_db.services.len(), 1);
    assert_eq!(
        synced_db.services[0].uuid,
        "0000180d-0000-1000-8000-00805f9b34fb"
    );
    assert_eq!(
        host.adv_seen
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .service_uuids,
        vec!["0000180d-0000-1000-8000-00805f9b34fb"]
    );

    srv.push_gatt_server_request(
        &sid_str,
        NativeGattServerRequest {
            request_id: 77,
            remote_address: "AA:BB:CC:DD:EE:01".to_owned(),
            remote_address_type: ADDR_TYPE_LE_PUBLIC,
            handle: 0x0012,
            offset: 0,
            op_kind: 0,
            value: Vec::new(),
            response_needed: true,
            prepared_write: false,
            execute_commit: false,
        },
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), reply_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        (77, 0, vec![0x55, 0x66])
    );

    // 6. RFCOMM stream relay via NativeStreamHandle.
    let (rf_zfd, _, _, _) = proxy
        .connect(3, vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60], 0, 0, 0, 1, 1)
        .await
        .expect("RFCOMM Connect");
    let rf_fd = Arc::new(OwnedFd::from(rf_zfd));
    send_pkt(&rf_fd, b"hello-rfcomm");
    assert_eq!(
        recv_pkt_async(Arc::clone(&rf_fd)).await,
        b"host:hello-rfcomm"
    );
    drop(rf_fd);

    // 7. Closing P2P D-Bus connection tears down session & decrements active count 1 -> 0.
    drop((signals, proxy, mgmt, acc_fd));
    drop(conn);
    let released = tokio::time::timeout(Duration::from_secs(5), release_rx.recv())
        .await
        .expect("release_session timeout")
        .unwrap();
    assert_eq!(released, sid_str);
    assert_eq!(host.active_sessions.load(Ordering::SeqCst), 0);

    srv.shutdown().await;
    let _ = guest_att_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_isolation_stream_eof_mgmt_disconnect_and_dual_mode_conns() {
    let sock_path = temp_sock("p2p-isolation");
    let (sync_tx, _sync_rx) = mpsc::unbounded_channel();
    let (reply_tx, _reply_rx) = mpsc::unbounded_channel();
    let (release_tx, _release_rx) = mpsc::unbounded_channel();
    let host = Arc::new(MockHost {
        active_sessions: AtomicU32::new(0),
        gatt_vals: Mutex::new(HashMap::new()),
        gatt_op_log: Mutex::new(Vec::new()),
        adv_seen: Mutex::new(None),
        last_session_id: Mutex::new(String::new()),
        sync_tx,
        reply_tx,
        release_tx,
    });
    let host_dyn: Arc<dyn BluetoothHost> = Arc::clone(&host) as Arc<dyn BluetoothHost>;
    let srv = BluetoothServer::start(
        sock_path.clone(),
        powered_adapter(),
        host_dyn,
        &tokio::runtime::Handle::current(),
    )
    .expect("start server");

    let connect_client = || {
        let p = sock_path.clone();
        async move {
            let std_stream = std::os::unix::net::UnixStream::connect(&p).expect("connect");
            let conn = zbus::connection::Builder::unix_stream(std_stream)
                .p2p()
                .auth_mechanism(AuthMechanism::External)
                .build()
                .await
                .expect("p2p client");
            let proxy = BluetoothProxy::new(&conn).await.expect("BluetoothProxy");
            (conn, proxy)
        }
    };

    let (conn_a, proxy_a) = connect_client().await;
    let (conn_b, proxy_b) = connect_client().await;
    let mut signals_a = MessageStream::from(&conn_a);

    // 1. Session B must not close Session A's listener or hijack/destroy Session A's accept token.
    let (lid_a, _) = proxy_a.listen(3, 0, 0, 0, 1).await.expect("Listen A");
    let err_close = proxy_b.close_listener(lid_a).await.unwrap_err();
    assert_eq!(err_close.errno(), asl_dbus::Errno::EACCES);

    srv.push_incoming_stream(lid_a, 100, "AA:BB:CC:DD:EE:01", ADDR_TYPE_BREDR, 512);
    let inc_msg = loop {
        let m = next_msg(&mut signals_a).await;
        if m.header()
            .member()
            .is_some_and(|n| n.as_str() == "Incoming")
        {
            break m;
        }
    };
    let (_, token_a, _, _, _): (u64, u64, Vec<u8>, u8, u16) = inc_msg.body().deserialize().unwrap();

    // Session B calling Accept(token_a) must get EACCES AND leave token_a intact for Session A.
    let err_accept = proxy_b.accept(token_a).await.unwrap_err();
    assert_eq!(err_accept.errno(), asl_dbus::Errno::EACCES);

    // Session A can still accept the incoming stream; MockHost::accept_stream drops the handle
    // immediately (simulating remote peer disconnect), so guest FD must observe clean EOF (0 bytes).
    let (acc_zfd, _, _, _) = proxy_a
        .accept(token_a)
        .await
        .expect("Accept A after B rejected");
    let acc_fd = Arc::new(OwnedFd::from(acc_zfd));
    let eof_pkt = recv_pkt_async(Arc::clone(&acc_fd)).await;
    assert!(
        eof_pkt.is_empty(),
        "remote peer disconnect must close host async_fd so guest gets EOF, got {} bytes",
        eof_pkt.len()
    );
    drop(acc_fd);

    proxy_a
        .close_listener(lid_a)
        .await
        .expect("owner close listener");

    // 2. Same peer MAC on both Classic BR/EDR (RFCOMM) and LE Public (GATT) must coexist in
    // active_conns, and MGMT_OP_DISCONNECT(bd, BR/EDR) must close ONLY the Classic stream.
    let dual_bd = vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
    let (gatt_zfd, _, _, _) = proxy_a
        .connect(0, dual_bd.clone(), ADDR_TYPE_LE_PUBLIC, 0, 4, 0, 1)
        .await
        .expect("LE GATT connect");
    let gatt_fd = Arc::new(OwnedFd::from(gatt_zfd));

    let (rf_zfd, _, _, _) = proxy_a
        .connect(3, dual_bd.clone(), ADDR_TYPE_BREDR, 0, 0, 1, 1)
        .await
        .expect("Classic RFCOMM connect");
    let rf_fd = Arc::new(OwnedFd::from(rf_zfd));

    let conns = proxy_a.get_conn_list().await.expect("GetConnList");
    assert_eq!(
        conns.len(),
        2,
        "dual-mode peer must have separate active_conns entries for BR/EDR and LE: {conns:?}"
    );

    let mgmt_zfd = proxy_a.open_mgmt().await.expect("OpenMgmt");
    let mgmt = Arc::new(OwnedFd::from(mgmt_zfd));
    let mut disc_params = dual_bd.clone();
    disc_params.push(ADDR_TYPE_BREDR);
    send_pkt(&mgmt, &mgmt_cmd(MGMT_OP_DISCONNECT, 0, &disc_params));

    // Classic RFCOMM stream must close and deliver EOF to guest.
    let rf_eof = recv_pkt_async(Arc::clone(&rf_fd)).await;
    assert!(
        rf_eof.is_empty(),
        "MGMT_OP_DISCONNECT must close associated RFCOMM stream"
    );

    // Wait briefly for stream pump cleanup; LE GATT connection must remain active.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let cur = proxy_a.get_conn_list().await.expect("GetConnList");
        if cur.len() == 1 {
            assert_eq!(cur[0].1, ADDR_TYPE_LE_PUBLIC);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected only LE connection remaining, got {cur:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    drop((
        signals_a, mgmt, rf_fd, gatt_fd, proxy_a, proxy_b, conn_a, conn_b,
    ));
    srv.shutdown().await;
}
