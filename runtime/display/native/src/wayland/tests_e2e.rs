//! End-to-end Wayland protocol test covering `wl_shm` Direct Scanout, `libxkbcommon` keymap,
//! `zwp_text_input_v3` IME, host->client clipboard, 3D `zwp_linux_dmabuf_v1` refcount/supersede,
//! and `Alt+F4` close shortcut.

use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wayland_client::Connection;
use wayland_client::protocol::wl_shm;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1;

use crate::bridge::{DisplayBackend, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DRM_FORMAT_ABGR8888, DmabufFormatSet};
use crate::syncobj_registry::SyncobjRegistry;

use super::input_decode::{EV_KEY, EV_SYN, KEY_F4, SYN_REPORT};
use super::shm::create_sealed_memfd;
use super::tests::{ClientState, MockBackend, MockEvents, push_ev, temp_socket_path, wait_until};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[test]
fn end_to_end_shm_direct_scanout_xkb_ime_clipboard_and_dmabuf() {
    let sock = temp_socket_path("e2e");
    let (senders, receivers) = WaylandServer::prepare_channels();
    let backend = Arc::new(MockBackend::new(senders.frame_result_sender()));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let sync_reg = Arc::new(SyncobjRegistry::new());
    let events = Arc::new(MockEvents::default());
    let cfg = DisplayConfig {
        width: 800,
        height: 600,
        refresh_mhz: 60_000,
        scale: 1.0,
        phys_width_mm: 70,
        phys_height_mm: 150,
    };

    let mut server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&gpu_reg),
        Arc::clone(&sync_reg),
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        cfg,
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    assert!(events.ready.load(Ordering::SeqCst));
    server.set_visibility(true);

    // Connect a real Wayland client inside an inner scope so dropping the scope closes the socket.
    {
        let stream = UnixStream::connect(&sock).expect("connect wayland-0");
        let conn = Connection::from_socket(stream).expect("wayland Connection");
        let mut eq = conn.new_event_queue::<ClientState>();
        let qh = eq.handle();
        let mut cs = ClientState::default();
        conn.display().get_registry(&qh, ());
        eq.roundtrip(&mut cs).expect("registry roundtrip");
        // Second roundtrip receives initial events emitted upon binding globals (e.g. wl_output.name).
        eq.roundtrip(&mut cs).expect("bound globals roundtrip");

        assert_eq!(cs.output_name.as_deref(), Some("ASL-1"));
        assert!(
            !cs.saw_deprecated_explicit_sync,
            "deprecated zwp_linux_explicit_synchronization_v1 must never be advertised"
        );
        let comp = cs.compositor.clone().expect("wl_compositor");
        let shm = cs.shm.clone().expect("wl_shm");
        let wm_base = cs.wm_base.clone().expect("xdg_wm_base");
        let seat = cs.seat.clone().expect("wl_seat");
        let dmabuf = cs.dmabuf.clone().expect("zwp_linux_dmabuf_v1");
        let ti_mgr = cs
            .text_input_mgr
            .clone()
            .expect("zwp_text_input_manager_v3");
        let dd_mgr = cs.data_dev_mgr.clone().expect("wl_data_device_manager");

        let _kbd = seat.get_keyboard(&qh, ());
        let _data_dev = dd_mgr.get_data_device(&seat, &qh, ());
        let text_input = ti_mgr.get_text_input(&seat, &qh, ());
        eq.roundtrip(&mut cs).expect("bind seat/ime/clipboard");
        assert!(cs.keymap_received, "libxkbcommon XKB keymap must be sent");

        // Create an xdg_toplevel + 800x600 XRGB8888 wl_shm buffer (opaque fullscreen -> Direct Scanout).
        let surf = comp.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        eq.roundtrip(&mut cs).expect("initial xdg configure");
        assert!(cs.xdg_configured);

        let pixels = vec![0x33u8; 800 * 600 * 4];
        let shm_fd = create_sealed_memfd("test-shm", &pixels).expect("shm memfd");
        let pool = shm.create_pool(shm_fd.as_fd(), pixels.len() as i32, &qh, ());
        let buf = pool.create_buffer(0, 800, 600, 800 * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surf.commit();
        eq.roundtrip(&mut cs).expect("2d shm commit");

        assert_eq!(events.active_windows.load(Ordering::SeqCst), 1);
        assert!(
            cs.surface_enters >= 1,
            "mapped wl_surface must receive wl_surface.enter(wl_output)"
        );
        assert_eq!(
            cs.buffer_released, 1,
            "2D shm wl_buffer releases immediately"
        );
        {
            let scenes = backend.scenes.lock().unwrap();
            let last_scene = scenes.last().expect("scene");
            assert_eq!(last_scene.1.len(), 1);
            assert_ne!(
                last_scene.1[0].flags & ROSETTA_LAYER_FLAG_DIRECT_SCANOUT,
                0,
                "fullscreen opaque single layer must hit Direct Scanout"
            );
        }

        // Test zwp_text_input_v3 serial echo + Android IME commit.
        text_input.enable();
        text_input.set_cursor_rectangle(10, 20, 4, 16);
        text_input.commit();
        eq.roundtrip(&mut cs).expect("ime enable commit");
        assert!(events.ime_active.load(Ordering::SeqCst));
        server.send_ime_commit(String::new(), "你好".into(), true, 0, 0);
        assert!(wait_until(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            !cs.ime_commits.is_empty()
        }));
        assert_eq!(cs.ime_commits, vec!["你好".to_string()]);
        assert_eq!(cs.ime_done_serials, vec![1]);

        // Test host -> client clipboard via pipe.
        server.set_clipboard("text/plain;charset=utf-8".into(), b"hello-rosetta".to_vec());
        assert!(wait_until(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.selection_offer.is_some()
        }));
        let offer = cs.selection_offer.take().unwrap();
        let (rfd, wfd) = rustix::pipe::pipe().expect("pipe");
        offer.receive("text/plain;charset=utf-8".into(), wfd.as_fd());
        drop(wfd);
        eq.roundtrip(&mut cs).expect("receive clipboard");
        let mut pasted = String::new();
        std::fs::File::from(rfd)
            .read_to_string(&mut pasted)
            .expect("read clipboard pipe");
        assert_eq!(pasted, "hello-rosetta");

        // Test 3D dmabuf import, headless supersede release, and ColorBuffer refcount.
        let dma_fd1 = create_sealed_memfd("test-dmabuf-1", &[0u8; 4096]).expect("dmabuf fd 1");
        let dma_fd2 = create_sealed_memfd("test-dmabuf-2", &[0u8; 4096]).expect("dmabuf fd 2");
        let (cb_3d_1, cb_3d_2) = (777u32, 778u32);
        backend.seed_cb(cb_3d_1);
        backend.seed_cb(cb_3d_2);
        gpu_reg
            .register_fd(dma_fd1.as_fd(), cb_3d_1)
            .expect("register dmabuf 1");
        gpu_reg
            .register_fd(dma_fd2.as_fd(), cb_3d_2)
            .expect("register dmabuf 2");
        let p1 = dmabuf.create_params(&qh, ());
        p1.add(dma_fd1.as_fd(), 0, 0, 800 * 4, 0, 0);
        let dma_buf1 = p1.create_immed(
            800,
            600,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        let p2 = dmabuf.create_params(&qh, ());
        p2.add(dma_fd2.as_fd(), 0, 0, 800 * 4, 0, 0);
        let dma_buf2 = p2.create_immed(
            800,
            600,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        eq.roundtrip(&mut cs).expect("create_immed dmabufs");
        assert_eq!(backend.ref_count(cb_3d_1), 2);
        // Hide output and supersede dma_buf1 with dma_buf2: dma_buf1 must release immediately.
        server.set_visibility(false);
        let before_rel = cs.buffer_released;
        surf.attach(Some(&dma_buf1), 0, 0);
        surf.commit();
        surf.attach(Some(&dma_buf2), 0, 0);
        surf.commit();
        eq.roundtrip(&mut cs).expect("headless 3d supersede");
        assert_eq!(
            cs.buffer_released,
            before_rel + 1,
            "superseded 3D dmabuf must release immediately when output is hidden"
        );
        // Test LeftAlt + F4 shortcut sends xdg_toplevel.close() while mapped, and its paired
        // release is also intercepted (never leaked as a stray key release to the client).
        let mut key_batch = Vec::new();
        push_ev(&mut key_batch, EV_KEY, 56, 1); // KEY_LEFTALT down
        push_ev(&mut key_batch, EV_SYN, SYN_REPORT, 0);
        push_ev(&mut key_batch, EV_KEY, KEY_F4 as u16, 1); // F4 down -> close
        push_ev(&mut key_batch, EV_SYN, SYN_REPORT, 0);
        push_ev(&mut key_batch, EV_KEY, KEY_F4 as u16, 0); // F4 up -> also intercepted
        push_ev(&mut key_batch, EV_SYN, SYN_REPORT, 0);
        push_ev(&mut key_batch, EV_KEY, 56, 0); // KEY_LEFTALT up
        push_ev(&mut key_batch, EV_SYN, SYN_REPORT, 0);
        server.send_input_events(key_batch);
        assert!(wait_until(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.toplevel_closed
        }));
        eq.roundtrip(&mut cs).expect("drain post-shortcut keys");
        assert!(
            cs.key_events.iter().all(|&(code, _)| code != KEY_F4),
            "intercepted WM shortcut must not leak press or release to client: {:?}",
            cs.key_events
        );

        // Detach and destroy 3D dmabuf buffers to verify wl_surface.leave and refcounts return to 1.
        surf.attach(None, 0, 0);
        surf.commit();
        dma_buf1.destroy();
        dma_buf2.destroy();
        eq.roundtrip(&mut cs).expect("destroy dmabuf wl_buffers");
        assert!(
            cs.surface_leaves >= 1,
            "unmapped wl_surface must receive wl_surface.leave(wl_output)"
        );
        assert_eq!(backend.ref_count(cb_3d_1), 1);
        assert_eq!(backend.ref_count(cb_3d_2), 1);
        server.set_visibility(true);
    }

    assert!(wait_until(Duration::from_secs(1), || {
        events.active_windows.load(Ordering::SeqCst) == 0
            && !events.ime_active.load(Ordering::SeqCst)
    }));
    server.stop();
    assert!(!events.ready.load(Ordering::SeqCst));
}
