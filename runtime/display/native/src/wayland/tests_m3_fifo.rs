//! `wp_fifo_v1`, `wp_tearing_control_v1`, `wp_color_management_v1`, and `xdg_activation_v1`
//! integration tests, including `FifoBarrierCachedState` clearance on `Submitted`, `Presented`,
//! and headless (`set_visibility(false)`) transitions.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wayland_client::Connection;
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1;

use crate::bridge::{
    ADATASPACE_BT2020_PQ, ADATASPACE_DISPLAY_P3, ADATASPACE_SCRGB_LINEAR, ADATASPACE_SRGB,
    FrameResult, ROSETTA_COMPOSE_DEVICE, ROSETTA_LAYER_FLAG_ALLOW_TEARING,
};
use crate::pixel::{DRM_FORMAT_ABGR2101010, DRM_FORMAT_MOD_INVALID};

use super::DisplayConfig;
use super::shm::create_sealed_memfd;
use super::tests::wait_until;
use super::tests_m3::{M3Client, TestServerHarness, spawn_test_server};

#[test]
fn fifo_barrier_tearing_color_management_and_activation() {
    let cfg = DisplayConfig {
        width: 800,
        height: 600,
        refresh_mhz: 120_000,
        scale: 1.0,
        phys_width_mm: 68,
        phys_height_mm: 152,
    };
    let TestServerHarness {
        sock,
        mut server,
        backend,
        gpu_reg,
        frame_tx,
        ..
    } = spawn_test_server("m3ext", cfg);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<M3Client>();
    let qh = eq.handle();
    let mut cs = M3Client::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();
    eq.roundtrip(&mut cs).unwrap();

    assert_eq!(cs.phys_mm, (68, 152));
    assert_eq!(cs.refresh_mhz, 120_000);
    assert!(cs.color_done, "wp_color_manager_v1 should emit done");

    let comp = cs.compositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let dmabuf = cs.dmabuf.as_ref().unwrap().clone();
    let fifo_mgr = cs.fifo_mgr.as_ref().unwrap().clone();
    let tearing_mgr = cs.tearing_mgr.as_ref().unwrap().clone();
    let color_mgr = cs.color_mgr.as_ref().unwrap().clone();
    let act = cs.activation.as_ref().unwrap().clone();

    let surf = comp.create_surface(&qh, ());
    let xdg_s = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg_s.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    // Create BT.2020 PQ (with HDR10 SMPTE 2086 + CTA-861.3 static metadata), Display-P3, and scRGB linear.
    let c_pq = color_mgr.create_parametric_creator(&qh, ());
    c_pq.set_primaries_named(wp_color_manager_v1::Primaries::Bt2020);
    c_pq.set_tf_named(wp_color_manager_v1::TransferFunction::St2084Pq);
    c_pq.set_mastering_display_primaries(
        708_000, 292_000, 170_000, 797_000, 131_000, 46_000, 312_700, 329_000,
    );
    c_pq.set_mastering_luminance(50, 1000);
    c_pq.set_max_cll(1000);
    c_pq.set_max_fall(400);
    let desc_pq = c_pq.create(&qh, ());

    let c_p3 = color_mgr.create_parametric_creator(&qh, ());
    c_p3.set_primaries_named(wp_color_manager_v1::Primaries::DisplayP3);
    c_p3.set_tf_named(wp_color_manager_v1::TransferFunction::Srgb);
    let desc_p3 = c_p3.create(&qh, ());

    let desc_scrgb = color_mgr.create_windows_scrgb(&qh, ());
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(cs.desc_ready_count, 3);

    let color_surf = color_mgr.get_surface(&surf, &qh, ());
    color_surf.set_image_description(&desc_pq, wp_color_manager_v1::RenderIntent::Perceptual);

    let tearing = tearing_mgr.get_tearing_control(&surf, &qh, ());
    tearing.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);

    let fifo = fifo_mgr.get_fifo(&surf, &qh, ());

    let dma1 = create_sealed_memfd("hdr-1", &[0u8; 4096]).unwrap();
    let dma2 = create_sealed_memfd("hdr-2", &[0u8; 4096]).unwrap();
    backend.seed_cb(701);
    backend.seed_cb(702);
    gpu_reg.register_fd(dma1.as_fd(), 701).unwrap();
    gpu_reg.register_fd(dma2.as_fd(), 702).unwrap();

    let p1 = dmabuf.create_params(&qh, ());
    p1.add(
        dma1.as_fd(),
        0,
        0,
        800 * 4,
        (DRM_FORMAT_MOD_INVALID >> 32) as u32,
        DRM_FORMAT_MOD_INVALID as u32,
    );
    let b1 = p1.create_immed(
        800,
        600,
        DRM_FORMAT_ABGR2101010,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );

    let p2 = dmabuf.create_params(&qh, ());
    p2.add(
        dma2.as_fd(),
        0,
        0,
        800 * 4,
        (DRM_FORMAT_MOD_INVALID >> 32) as u32,
        DRM_FORMAT_MOD_INVALID as u32,
    );
    let b2 = p2.create_immed(
        800,
        600,
        DRM_FORMAT_ABGR2101010,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );

    // Pause auto_present so we can observe FIFO wait_barrier holding commit #2 until Submitted.
    backend.auto_present.store(false, Ordering::SeqCst);
    surf.attach(Some(&b1), 0, 0);
    fifo.set_barrier();
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    assert!(wait_until(Duration::from_secs(2), || {
        let scenes = backend.scenes.lock().unwrap();
        scenes.last().is_some_and(|(_, layers)| {
            layers.iter().any(|l| {
                l.compose_mode == ROSETTA_COMPOSE_DEVICE
                    && l.cb_handle == 701
                    && l.dataspace == ADATASPACE_BT2020_PQ
                    && l.damage_rect.is_none()
                    && l.hdr_metadata.smpte2086.is_some_and(|m| {
                        (m.max_luminance - 1000.0).abs() < 1e-3
                            && (m.min_luminance - 0.005).abs() < 1e-5
                    })
                    && l.hdr_metadata.cta861_3.is_some_and(|c| {
                        (c.max_content_light_level - 1000.0).abs() < 1e-3
                            && (c.max_frame_average_light_level - 400.0).abs() < 1e-3
                    })
                    && (l.flags & ROSETTA_LAYER_FLAG_ALLOW_TEARING) != 0
            })
        })
    }));

    // Commit #2 sets wait_barrier + Display-P3 + partial buffer damage; must stay blocked while frame 1 hasn't Submitted.
    let seq_before = backend.scenes.lock().unwrap().last().unwrap().0;
    color_surf.set_image_description(&desc_p3, wp_color_manager_v1::RenderIntent::Relative);
    surf.attach(Some(&b2), 0, 0);
    surf.damage_buffer(10, 20, 120, 80);
    fifo.wait_barrier();
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(
        backend.scenes.lock().unwrap().last().unwrap().0,
        seq_before,
        "wp_fifo_v1.wait_barrier must block commit #2 until frame #1 submits"
    );

    // Deliver FrameResult::Submitted -> barrier clears -> commit #2 submits with ADATASPACE_DISPLAY_P3.
    backend.auto_present.store(true, Ordering::SeqCst);
    frame_tx(FrameResult::Submitted { seq: seq_before });
    assert!(wait_until(Duration::from_secs(2), || {
        let scenes = backend.scenes.lock().unwrap();
        scenes.last().is_some_and(|(_, layers)| {
            layers.iter().any(|l| {
                l.compose_mode == ROSETTA_COMPOSE_DEVICE
                    && l.cb_handle == 702
                    && l.dataspace == ADATASPACE_DISPLAY_P3
                    && l.hdr_metadata.smpte2086.is_none()
                    && l.hdr_metadata.cta861_3.is_none()
                    && l.damage_rect
                        == Some(crate::pixel::PixelRect {
                            x: 10,
                            y: 20,
                            width: 120,
                            height: 80,
                        })
            })
        })
    }));

    // Verify scRGB linear and unset -> sRGB.
    color_surf.set_image_description(&desc_scrgb, wp_color_manager_v1::RenderIntent::Perceptual);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        backend
            .scenes
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(_, ls)| {
                ls.iter()
                    .any(|l| l.cb_handle == 702 && l.dataspace == ADATASPACE_SCRGB_LINEAR)
            })
    }));

    color_surf.unset_image_description();
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        backend
            .scenes
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(_, ls)| {
                ls.iter()
                    .any(|l| l.cb_handle == 702 && l.dataspace == ADATASPACE_SRGB)
            })
    }));

    // Verify xdg_activation_v1 token roundtrip activates a second toplevel.
    let surf2 = comp.create_surface(&qh, ());
    let xdg2 = wm.get_xdg_surface(&surf2, &qh, ());
    let _tl2 = xdg2.get_toplevel(&qh, ());
    surf2.commit();
    eq.roundtrip(&mut cs).unwrap();
    surf2.attach(Some(&b1), 0, 0);
    surf2.commit();
    eq.roundtrip(&mut cs).unwrap();

    cs.activated_toplevels.clear();
    let tok = act.get_activation_token(&qh, ());
    tok.set_app_id("test.app".into());
    tok.set_surface(&surf2);
    tok.commit();
    eq.roundtrip(&mut cs).unwrap();
    let token_str = cs.activation_token.clone().expect("activation token");
    act.activate(token_str, &surf);
    eq.roundtrip(&mut cs).unwrap();
    assert!(cs.activated_toplevels.contains(&true));

    server.stop();
}

#[test]
fn fifo_barrier_clears_on_presented_and_hidden() {
    let cfg = DisplayConfig {
        width: 800,
        height: 600,
        refresh_mhz: 60_000,
        scale: 1.0,
        phys_width_mm: 70,
        phys_height_mm: 150,
    };
    let TestServerHarness {
        sock,
        mut server,
        backend,
        frame_tx,
        ..
    } = spawn_test_server("fifo-paths", cfg);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<M3Client>();
    let qh = eq.handle();
    let mut cs = M3Client::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let spb = cs.spb.as_ref().unwrap().clone();
    let fifo_mgr = cs.fifo_mgr.as_ref().unwrap().clone();

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let fifo = fifo_mgr.get_fifo(&surf, &qh, ());
    let red = spb.create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &qh, ());
    let green = spb.create_u32_rgba_buffer(0, u32::MAX, 0, u32::MAX, &qh, ());
    let blue = spb.create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &qh, ());

    // 1. Hold auto_present, commit red with set_barrier, then commit green with wait_barrier.
    backend.auto_present.store(false, Ordering::SeqCst);
    surf.attach(Some(&red), 0, 0);
    fifo.set_barrier();
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        backend
            .scenes
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(_, ls)| ls.iter().any(|l| l.color_r == 255))
    }));
    let seq1 = backend.scenes.lock().unwrap().last().unwrap().0;

    surf.attach(Some(&green), 0, 0);
    fifo.wait_barrier();
    fifo.set_barrier();
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(backend.scenes.lock().unwrap().last().unwrap().0, seq1);

    // Direct Presented (without prior Submitted) must clear the FIFO barrier.
    frame_tx(FrameResult::Presented {
        seq: seq1,
        vsync_time_ns: 16_666_667,
        release_fences: Default::default(),
    });
    assert!(wait_until(Duration::from_secs(2), || {
        backend
            .scenes
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(_, ls)| ls.iter().any(|l| l.color_g == 255))
    }));
    let seq2 = backend.scenes.lock().unwrap().last().unwrap().0;

    // 2. While green's barrier is active and blue waits on it, hiding the output
    // (`set_visibility(false)`) must clear the barrier immediately so headless clients never stall.
    surf.attach(Some(&blue), 0, 0);
    fifo.wait_barrier();
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(backend.scenes.lock().unwrap().last().unwrap().0, seq2);

    server.set_visibility(false);
    eq.roundtrip(&mut cs).unwrap();
    backend.auto_present.store(true, Ordering::SeqCst);
    frame_tx(FrameResult::Presented {
        seq: seq2,
        vsync_time_ns: 33_333_334,
        release_fences: Default::default(),
    });
    server.set_visibility(true);
    assert!(wait_until(Duration::from_secs(2), || {
        backend
            .scenes
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(_, ls)| ls.iter().any(|l| l.color_b == 255))
    }));

    server.stop();
}
