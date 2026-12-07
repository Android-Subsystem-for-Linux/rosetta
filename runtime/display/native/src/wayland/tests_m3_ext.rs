//! Dual-tranche / NV12 `zwp_linux_dmabuf_v1`, `wl_data_device` DnD, `zwp_pointer_gestures_v1`,
//! `zwp_idle_inhibit_manager_v1`, live `wl_output` metrics, and `zwp_pointer_constraints_v1`
//! lock/unlock lifecycle tests.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wayland_client::Connection;
use wayland_client::protocol::wl_data_device_manager;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1;

use crate::pixel::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12};

use super::DisplayConfig;
use super::input_decode::{ABS_X, ABS_Y, BTN_MOUSE_MIN, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT};
use super::shm::create_sealed_memfd;
use super::tests::{push_ev, wait_until};
use super::tests_m3::{M3Client, TestServerHarness, spawn_test_server};

#[test]
fn dmabuf_dual_tranche_multiplane_nv12_dnd_gestures_idle_and_metrics() {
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
        gpu_reg,
        events,
        ..
    } = spawn_test_server("m3full", cfg);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<M3Client>();
    let qh = eq.handle();
    let mut cs = M3Client::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();
    eq.roundtrip(&mut cs).unwrap();

    // 1. Verify dual-tranche feedback (Tranche 0 = Scanout, Tranche 1 = linear fallback).
    let dmabuf = cs.dmabuf.as_ref().unwrap().clone();
    let _fb = dmabuf.get_default_feedback(&qh, ());
    eq.roundtrip(&mut cs).unwrap();
    assert!(cs.feedback_done);
    assert_eq!(cs.tranche_count, 2);
    assert_eq!(cs.tranche_flags, vec![1, 0]);

    // 2. Verify 2-plane NV12 import with DRM_FORMAT_MOD_INVALID (both planes same AHB FD).
    let nv12_fd = create_sealed_memfd("nv12-ahb", &[0u8; 4096]).unwrap();
    backend.seed_cb(808);
    gpu_reg.register_fd(nv12_fd.as_fd(), 808).unwrap();
    let params = dmabuf.create_params(&qh, ());
    let inv_hi = (DRM_FORMAT_MOD_INVALID >> 32) as u32;
    let inv_lo = DRM_FORMAT_MOD_INVALID as u32;
    params.add(nv12_fd.as_fd(), 0, 0, 640, inv_hi, inv_lo);
    params.add(nv12_fd.as_fd(), 1, 640 * 480, 640, inv_hi, inv_lo);
    let nv12_buf = params.create_immed(
        640,
        480,
        DRM_FORMAT_NV12,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );

    let comp = cs.compositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    // 3. Idle inhibitor only activates once surface is mapped, and clears on destroy.
    let idle_mgr = cs.idle_inhibit.as_ref().unwrap().clone();
    let inhib = idle_mgr.create_inhibitor(&surf, &qh, ());
    eq.roundtrip(&mut cs).unwrap();
    assert!(!events.idle_inhibited.load(Ordering::SeqCst));

    surf.attach(Some(&nv12_buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        events.idle_inhibited.load(Ordering::SeqCst)
    }));
    inhib.destroy();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        !events.idle_inhibited.load(Ordering::SeqCst)
    }));

    // 4. Verify pointer gestures v3 objects bind cleanly.
    let seat = cs.seat.as_ref().unwrap().clone();
    let ptr = seat.get_pointer(&qh, ());
    let gest = cs.gestures.as_ref().unwrap().clone();
    let _swipe = gest.get_swipe_gesture(&ptr, &qh, ());
    let _pinch = gest.get_pinch_gesture(&ptr, &qh, ());
    let _hold = gest.get_hold_gesture(&ptr, &qh, ());
    eq.roundtrip(&mut cs).unwrap();

    // 5. Verify full wl_data_device DnD lifecycle: press -> start_drag(serial) -> enter -> motion -> drop -> finish.
    let ddm = cs.data_dev_mgr.as_ref().unwrap().clone();
    let dev = ddm.get_data_device(&seat, &qh, ());
    let src = ddm.create_data_source(&qh, ());
    src.offer("text/plain".into());
    src.set_actions(wl_data_device_manager::DndAction::Copy);
    // Position pointer over centered 640x480 window (origin 80, 60 -> center 400, 300) and press button
    // so Smithay's wl_data_device.start_drag validates the implicit button grab serial per Wayland spec.
    let mut press_ev = Vec::new();
    push_ev(&mut press_ev, EV_ABS, ABS_X, 32768);
    push_ev(&mut press_ev, EV_ABS, ABS_Y, 32768);
    push_ev(&mut press_ev, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut press_ev, EV_KEY, BTN_MOUSE_MIN, 1);
    push_ev(&mut press_ev, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(press_ev);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        cs.last_button_serial != 0
    }));

    dev.start_drag(Some(&src), &surf, None, cs.last_button_serial);
    eq.roundtrip(&mut cs).unwrap();
    eq.roundtrip(&mut cs).unwrap();
    assert!(cs.dnd_entered);
    assert_eq!(cs.dnd_source_target.as_deref(), Some("text/plain"));
    assert_eq!(
        cs.dnd_chosen_action,
        wl_data_device_manager::DndAction::Copy.bits()
    );

    // Move pointer slightly during drag -> wl_data_device.motion; release button -> drop.
    let enters_before_drop = cs.pointer_enters;
    let mut drag_ev = Vec::new();
    push_ev(&mut drag_ev, EV_ABS, ABS_X, 33000);
    push_ev(&mut drag_ev, EV_ABS, ABS_Y, 33000);
    push_ev(&mut drag_ev, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut drag_ev, EV_KEY, BTN_MOUSE_MIN, 0);
    push_ev(&mut drag_ev, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(drag_ev);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        cs.dnd_dropped && cs.dnd_source_drop_performed && cs.pointer_enters > enters_before_drop
    }));
    assert!(cs.dnd_motions >= 1);

    cs.dnd_offer.as_ref().unwrap().finish();
    eq.roundtrip(&mut cs).unwrap();
    assert!(cs.dnd_source_finished);

    // 6. Verify live refresh rate + physical size update via update_display_metrics.
    let _ = DRM_FORMAT_MOD_LINEAR;
    server.update_display_metrics(90_000, 72, 156);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        cs.refresh_mhz == 90_000 && cs.phys_mm == (72, 156)
    }));

    server.stop();
}

#[test]
fn pointer_constraints_lock_destroy_and_surface_destroy_clears_lock() {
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
        events,
        ..
    } = spawn_test_server("ptr-lock", cfg);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<M3Client>();
    let qh = eq.handle();
    let mut cs = M3Client::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let spb = cs.spb.as_ref().unwrap().clone();
    let seat = cs.seat.as_ref().unwrap().clone();
    let constraints = cs.pointer_constraints.as_ref().unwrap().clone();

    let ptr = seat.get_pointer(&qh, ());
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let buf = spb.create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    // 1. Lock pointer on focused surface -> client receives locked + host gets on_pointer_lock(true).
    let locked = constraints.lock_pointer(
        &surf,
        &ptr,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        cs.pointer_locked_events >= 1 && events.pointer_locked.load(Ordering::SeqCst)
    }));

    // 2. Destroying zwp_locked_pointer_v1 fires PointerConstraintsHandler::remove_constraint -> unlock.
    locked.destroy();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        !events.pointer_locked.load(Ordering::SeqCst)
    }));

    // 3. Re-locking and destroying the locked surface also releases host pointer lock cleanly.
    let _locked2 = constraints.lock_pointer(
        &surf,
        &ptr,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        events.pointer_locked.load(Ordering::SeqCst)
    }));

    tl.destroy();
    xdg.destroy();
    surf.destroy();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        !events.pointer_locked.load(Ordering::SeqCst)
    }));

    server.stop();
}

#[test]
fn pointer_lock_unlocks_on_minimize_unmap_and_confine_clamps_pointer() {
    use super::input_decode::KEY_DOWN;
    use wayland_client::protocol::wl_shm;
    const KEY_LEFTMETA: u16 = 125;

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
        events,
        ..
    } = spawn_test_server("ptr-lock-min", cfg);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<M3Client>();
    let qh = eq.handle();
    let mut cs = M3Client::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let shm = cs.shm.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let seat = cs.seat.as_ref().unwrap().clone();
    let constraints = cs.pointer_constraints.as_ref().unwrap().clone();

    let ptr = seat.get_pointer(&qh, ());
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let fd = create_sealed_memfd("lock-win", &vec![0xFFu8; 200 * 100 * 4]).unwrap();
    let pool = shm.create_pool(fd.as_fd(), 200 * 100 * 4, &qh, ());
    let buf = pool.create_buffer(0, 200, 100, 200 * 4, wl_shm::Format::Xrgb8888, &qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    // 1. Lock pointer, then minimize via Super+Down -> lock must deactivate immediately.
    let locked = constraints.lock_pointer(
        &surf,
        &ptr,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        events.pointer_locked.load(Ordering::SeqCst)
    }));

    let mut min_keys = Vec::new();
    push_ev(&mut min_keys, EV_KEY, KEY_LEFTMETA, 1);
    push_ev(&mut min_keys, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut min_keys, EV_KEY, KEY_DOWN as u16, 1);
    push_ev(&mut min_keys, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut min_keys, EV_KEY, KEY_DOWN as u16, 0);
    push_ev(&mut min_keys, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut min_keys, EV_KEY, KEY_LEFTMETA, 0);
    push_ev(&mut min_keys, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(min_keys);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        !events.pointer_locked.load(Ordering::SeqCst) && cs.pointer_unlocked_events >= 1
    }));
    locked.destroy();
    eq.roundtrip(&mut cs).unwrap();

    // 2. Restore window (Alt+Tab), re-lock, then unmap (attach null) -> lock must deactivate.
    let mut restore_keys = Vec::new();
    push_ev(&mut restore_keys, EV_KEY, 56, 1); // KEY_LEFTALT
    push_ev(&mut restore_keys, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut restore_keys, EV_KEY, 15, 1); // KEY_TAB
    push_ev(&mut restore_keys, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut restore_keys, EV_KEY, 15, 0);
    push_ev(&mut restore_keys, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut restore_keys, EV_KEY, 56, 0);
    push_ev(&mut restore_keys, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(restore_keys);
    eq.roundtrip(&mut cs).unwrap();

    let locked2 = constraints.lock_pointer(
        &surf,
        &ptr,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        events.pointer_locked.load(Ordering::SeqCst)
    }));
    let unlocks_before = cs.pointer_unlocked_events;
    surf.attach(None, 0, 0);
    surf.commit();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        !events.pointer_locked.load(Ordering::SeqCst) && cs.pointer_unlocked_events > unlocks_before
    }));
    locked2.destroy();

    // 3. Re-map window (centered at 300,250 size 200x100) and confine pointer -> cursor stays
    // clamped inside [0..200, 0..100] without triggering Android pointer lock.
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let _confined = constraints.confine_pointer(
        &surf,
        &ptr,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        cs.pointer_confined_events >= 1
    }));
    assert!(!events.pointer_locked.load(Ordering::SeqCst));

    cs.pointer_motions.clear();
    let mut far_move = Vec::new();
    push_ev(&mut far_move, EV_ABS, ABS_X, 65000);
    push_ev(&mut far_move, EV_ABS, ABS_Y, 65000);
    push_ev(&mut far_move, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(far_move);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        !cs.pointer_motions.is_empty()
    }));
    let (sx, sy) = *cs.pointer_motions.last().unwrap();
    assert!(
        (0.0..200.0).contains(&sx) && (0.0..100.0).contains(&sy),
        "confined pointer escaped surface bounds: ({sx}, {sy})"
    );

    server.stop();
}
