//! Host tests for `InputHub` (`evdev` + IME channel) and `AgentBridge` (P2P D-Bus).

use std::future::poll_fn;
use std::os::fd::AsFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asl_abi_input::{GeometryPacket, ImeCommitHeader};
use asl_dbus_contracts::agent::GraphicsAgentProxy;
use asl_media::seqpacket::connect_seqpacket as connect_client;
use futures_core::Stream;
use zbus::connection::AuthMechanism;
use zerocopy::{FromBytes, IntoBytes};

use super::agent::{AgentBridge, MAX_CLIPBOARD_BYTES};
use super::input::{
    INPUT_DEV_ABS_MOUSE, INPUT_DEV_GEOMETRY, INPUT_DEV_GRAPHICS_TABLET, INPUT_DEV_IME_COMMIT,
    INPUT_DEV_KEYBOARD, INPUT_DEV_REL_MOUSE, INPUT_DEV_STYLUS, INPUT_DEV_TOUCH, INPUT_DEV_TOUCHPAD,
    INPUT_NUM_DEVICES, InputHub, encode_geometry_packet,
};
use super::server::KmsEvents;
use super::tests::{RecordedEvents, TestDir, recv_packet_blocking, send_packet_blocking};

#[tokio::test]
async fn input_hub_delivers_geometry_evdev_and_ime_over_channel() {
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RecordedIme {
        preedit: String,
        commit: String,
        clear_preedit: bool,
        del_before: i32,
        del_after: i32,
    }
    let dir = TestDir::new("input");
    let sock_path = dir.0.join("input");
    let ime_log: Arc<Mutex<Vec<RecordedIme>>> = Arc::new(Mutex::new(Vec::new()));
    let ime_log_cb = Arc::clone(&ime_log);
    let activity_count = Arc::new(AtomicUsize::new(0));
    let activity_cb = Arc::clone(&activity_count);
    let hub = InputHub::start(
        sock_path.clone(),
        Arc::new(
            move |preedit, commit, clear_preedit, del_before, del_after| {
                ime_log_cb.lock().unwrap().push(RecordedIme {
                    preedit,
                    commit,
                    clear_preedit,
                    del_before,
                    del_after,
                });
            },
        ),
        Some(Arc::new(move || {
            activity_cb.fetch_add(1, Ordering::Relaxed);
        })),
        &tokio::runtime::Handle::current(),
    )
    .expect("start InputHub");
    hub.update_geometry_mm(INPUT_DEV_TOUCH, 69, 154);

    let reader = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect input");
        let mut buf = vec![0u8; 1024];
        let (n, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv geometry");
        assert_eq!(n, 12);
        let (geom, _) = GeometryPacket::read_from_prefix(&buf[..n]).expect("geometry packet");
        assert_eq!(geom.dev_idx, INPUT_DEV_GEOMETRY);
        assert_eq!(geom.target_dev_idx, INPUT_DEV_TOUCH);
        assert_eq!((geom.width_mm, geom.height_mm), (69, 154));

        let (n2, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv key pkt");
        assert_eq!(n2, 28);
        assert_eq!(buf[0], INPUT_DEV_KEYBOARD);
        assert_eq!(buf[1], 1);
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let client_fd = hub.open_channel().expect("open_channel");
    let mut key_pkt = vec![0u8; 28];
    key_pkt[0] = INPUT_DEV_KEYBOARD;
    key_pkt[1] = 1;
    send_packet_blocking(client_fd.as_fd(), &key_pkt, &[]).expect("send key pkt");

    let preedit = "ni";
    let commit = "你";
    let hdr = ImeCommitHeader {
        dev_idx: INPUT_DEV_IME_COMMIT,
        flags: 1,
        reserved: [0; 2],
        delete_before: 1,
        delete_after: 0,
        preedit_len: preedit.len() as u32,
        commit_len: commit.len() as u32,
    };
    let mut ime_pkt = Vec::new();
    ime_pkt.extend_from_slice(hdr.as_bytes());
    ime_pkt.extend_from_slice(preedit.as_bytes());
    ime_pkt.extend_from_slice(commit.as_bytes());
    send_packet_blocking(client_fd.as_fd(), &ime_pkt, &[]).expect("send ime pkt");

    reader.await.expect("input reader");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        ime_log.lock().unwrap().clone(),
        vec![RecordedIme {
            preedit: "ni".to_owned(),
            commit: "你".to_owned(),
            clear_preedit: true,
            del_before: 1,
            del_after: 0,
        }]
    );
    assert_eq!(activity_count.load(Ordering::Relaxed), 2);
    hub.shutdown().await;
}

#[tokio::test]
async fn input_hub_routes_seven_devices_and_replays_per_device_geometry() {
    assert_eq!(INPUT_NUM_DEVICES, 7);
    let dir = TestDir::new("input-7dev");
    let sock_path = dir.0.join("input");
    let hub = InputHub::start(
        sock_path.clone(),
        Arc::new(|_, _, _, _, _| {}),
        None,
        &tokio::runtime::Handle::current(),
    )
    .expect("start InputHub");
    hub.update_geometry_mm(INPUT_DEV_TOUCH, 70, 155);

    let path1 = sock_path.clone();
    let reader1 = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&path1).expect("connect input #1");
        let mut buf = vec![0u8; 1024];
        let recv_geom = |s: &std::os::fd::OwnedFd, b: &mut [u8]| {
            let (n, _) = recv_packet_blocking(s.as_fd(), b).expect("recv geom");
            GeometryPacket::read_from_bytes(&b[..n]).expect("valid GeometryPacket")
        };

        // Initial connect replays DEV_TOUCH geometry.
        let g0 = recv_geom(&sock, &mut buf);
        assert_eq!(
            (g0.dev_idx, g0.target_dev_idx, g0.width_mm, g0.height_mm),
            (INPUT_DEV_GEOMETRY, INPUT_DEV_TOUCH, 70, 155)
        );
        // Live per-device geometry packets sent over app channel for stylus & graphics tablet.
        let g4 = recv_geom(&sock, &mut buf);
        assert_eq!(
            (g4.dev_idx, g4.target_dev_idx, g4.width_mm, g4.height_mm),
            (INPUT_DEV_GEOMETRY, INPUT_DEV_STYLUS, 71, 156)
        );
        let g5 = recv_geom(&sock, &mut buf);
        assert_eq!(
            (g5.dev_idx, g5.target_dev_idx, g5.width_mm, g5.height_mm),
            (INPUT_DEV_GEOMETRY, INPUT_DEV_GRAPHICS_TABLET, 68, 150)
        );

        // All 7 valid devices (0..=6) arrive in order; out-of-range dev_idx 7 is dropped.
        let expected_devs = [
            INPUT_DEV_TOUCH,
            INPUT_DEV_KEYBOARD,
            INPUT_DEV_REL_MOUSE,
            INPUT_DEV_ABS_MOUSE,
            INPUT_DEV_STYLUS,
            INPUT_DEV_GRAPHICS_TABLET,
            INPUT_DEV_TOUCHPAD,
            INPUT_DEV_STYLUS,
        ];
        for expected in expected_devs {
            let (n, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("recv evdev");
            assert_eq!(n, 28);
            assert_eq!(buf[0], expected);
        }
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let client_fd = hub.open_channel().expect("open_channel");
    // Duplicate geometry for DEV_TOUCH is deduplicated and not re-sent before DEV_STYLUS.
    send_packet_blocking(
        client_fd.as_fd(),
        &encode_geometry_packet(INPUT_DEV_TOUCH, 70, 155),
        &[],
    )
    .expect("send duplicate touch geom");
    send_packet_blocking(
        client_fd.as_fd(),
        &encode_geometry_packet(INPUT_DEV_STYLUS, 71, 156),
        &[],
    )
    .expect("send stylus geom");
    send_packet_blocking(
        client_fd.as_fd(),
        &encode_geometry_packet(INPUT_DEV_GRAPHICS_TABLET, 68, 150),
        &[],
    )
    .expect("send tablet geom");
    for dev in 0..=(INPUT_NUM_DEVICES as u8) {
        let mut pkt = vec![0u8; 28];
        pkt[0] = dev;
        pkt[1] = 1;
        send_packet_blocking(client_fd.as_fd(), &pkt, &[]).expect("send dev pkt");
    }
    let mut sentinel = vec![0u8; 28];
    sentinel[0] = INPUT_DEV_STYLUS;
    sentinel[1] = 1;
    send_packet_blocking(client_fd.as_fd(), &sentinel, &[]).expect("send sentinel");

    reader1.await.expect("reader1");

    // Reconnect Sentry client and verify all 3 per-device geometries replay intact.
    let reader2 = tokio::task::spawn_blocking(move || {
        let sock = connect_client(&sock_path).expect("connect input #2");
        let mut buf = vec![0u8; 1024];
        let mut replayed = Vec::new();
        for _ in 0..3 {
            let (n, _) = recv_packet_blocking(sock.as_fd(), &mut buf).expect("replay geom");
            let g = GeometryPacket::read_from_bytes(&buf[..n]).expect("valid replay geom");
            replayed.push((g.target_dev_idx, g.width_mm, g.height_mm));
        }
        assert_eq!(
            replayed,
            vec![
                (INPUT_DEV_TOUCH, 70, 155),
                (INPUT_DEV_STYLUS, 71, 156),
                (INPUT_DEV_GRAPHICS_TABLET, 68, 150),
            ]
        );
    });
    reader2.await.expect("reader2");
    hub.shutdown().await;
}

async fn connect_agent_proxy(
    sock_path: &std::path::Path,
) -> (zbus::Connection, GraphicsAgentProxy<'static>) {
    let std_stream = std::os::unix::net::UnixStream::connect(sock_path).expect("connect agent");
    let conn = zbus::connection::Builder::unix_stream(std_stream)
        .p2p()
        .auth_mechanism(AuthMechanism::Anonymous)
        .build()
        .await
        .expect("p2p anonymous handshake");
    let proxy = GraphicsAgentProxy::new(&conn)
        .await
        .expect("GraphicsAgentProxy");
    (conn, proxy)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_bridge_exchanges_ime_clipboard_and_inhibit_messages() {
    let dir = TestDir::new("agent");
    let sock_path = dir.0.join("s").join("agent");
    let events = Arc::new(RecordedEvents::default());
    let output_mgr_active = Arc::new(AtomicBool::new(false));
    let om_flag = Arc::clone(&output_mgr_active);
    let bridge = AgentBridge::start(
        sock_path.clone(),
        Arc::clone(&events) as Arc<dyn KmsEvents>,
        Arc::new(move |active| om_flag.store(active, Ordering::Release)),
        &tokio::runtime::Handle::current(),
    )
    .expect("start AgentBridge");
    bridge.set_display_config(1080, 2400, 120_000, 2.0);
    bridge.set_safe_area(94, 48, 0, 0);

    let (conn, proxy) = connect_agent_proxy(&sock_path).await;
    let mut ime_stream = proxy
        .receive_ime_update()
        .await
        .expect("receive_ime_update");

    let (has_cfg, w, h, refresh_mhz, scale, _occ, top, bottom, left, right) =
        proxy.get_initial_state().await.expect("get_initial_state");
    assert!(has_cfg);
    assert_eq!((top, bottom, left, right), (94, 48, 0, 0));
    assert_eq!((w, h, refresh_mhz), (1080, 2400, 120_000));
    assert!((scale - 2.0).abs() < 1e-5);

    proxy
        .report_ime_state(true, 0.2, 0.85, 0.01, 0.03, 7, 0, true)
        .await
        .expect("report_ime_state");
    proxy
        .report_clipboard("text/plain;charset=utf-8".into(), b"hello".to_vec())
        .await
        .expect("report_clipboard");
    proxy
        .set_idle_inhibit(true)
        .await
        .expect("set_idle_inhibit");
    proxy
        .toggle_manual_ime(true)
        .await
        .expect("toggle_manual_ime");
    proxy
        .report_output_manager(true)
        .await
        .expect("report_output_manager");

    assert!(events.ime_active.load(Ordering::Acquire));
    assert!(events.ime_has_cursor.load(Ordering::Acquire));
    let (cx, cy, cw, ch) = events.ime_cursor_rect.lock().unwrap().expect("cursor rect");
    assert!((cx - 0.2).abs() < 1e-5 && (cy - 0.85).abs() < 1e-5);
    assert!((cw - 0.01).abs() < 1e-5 && (ch - 0.03).abs() < 1e-5);
    assert_eq!(events.ime_purpose.load(Ordering::Acquire), 7);
    assert!(events.idle_inhibited.load(Ordering::Acquire));
    assert!(output_mgr_active.load(Ordering::Acquire));
    assert_eq!(*events.manual_toggle.lock().unwrap(), Some(true));
    assert_eq!(
        *events.clipboard.lock().unwrap(),
        Some(("text/plain;charset=utf-8".into(), b"hello".to_vec()))
    );

    // Exact 128 KiB payload is delivered; anything exceeding 128 KiB or empty is dropped.
    let exact_cap = vec![b'x'; MAX_CLIPBOARD_BYTES];
    proxy
        .report_clipboard("text/plain;charset=utf-8".into(), exact_cap.clone())
        .await
        .expect("report_clipboard exact cap");
    assert_eq!(
        *events.clipboard.lock().unwrap(),
        Some(("text/plain;charset=utf-8".into(), exact_cap))
    );

    *events.clipboard.lock().unwrap() = None;
    proxy
        .report_clipboard(
            "text/plain;charset=utf-8".into(),
            vec![b'y'; MAX_CLIPBOARD_BYTES + 1],
        )
        .await
        .expect("report_clipboard oversized");
    proxy
        .report_clipboard("text/plain;charset=utf-8".into(), Vec::new())
        .await
        .expect("report_clipboard empty");
    proxy
        .report_clipboard("image/png".into(), b"png".to_vec())
        .await
        .expect("report_clipboard non-text");
    assert_eq!(*events.clipboard.lock().unwrap(), None);

    bridge.send_ime_commit("", "你好", true, 1, 0);
    let sig = tokio::time::timeout(
        Duration::from_secs(3),
        poll_fn(|cx| Pin::new(&mut ime_stream).poll_next(cx)),
    )
    .await
    .expect("ImeUpdate signal timeout")
    .expect("ImeUpdate stream ended");
    let args = sig.args().expect("ImeUpdate args");
    assert_eq!(
        (
            args.commit_text.as_str(),
            args.clear_preedit,
            args.delete_before_utf16
        ),
        ("你好", true, 1)
    );

    drop((ime_stream, proxy, conn));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while events.ime_active.load(Ordering::Acquire)
        || events.idle_inhibited.load(Ordering::Acquire)
        || output_mgr_active.load(Ordering::Acquire)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "disconnect cleanup timed out"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    bridge.shutdown().await;
}
