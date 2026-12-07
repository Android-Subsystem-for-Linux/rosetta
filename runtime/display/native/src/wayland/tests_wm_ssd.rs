//! Host-side SSD 3-state negotiation, fullscreen Z-order + Tier 1 `DIRECT_SCANOUT` occlusion
//! culling, and WM hotkey integration tests.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use wayland_client::Connection;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1;
use wayland_protocols::xdg::shell::client::xdg_toplevel;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::bridge::{ROSETTA_BLEND_NONE, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT};
use crate::pixel::DRM_FORMAT_XBGR8888;

use super::input_decode::{BTN_LEFT, KEY_DOWN, KEY_F11, KEY_LEFT, KEY_RIGHT, KEY_TAB, KEY_UP};
use super::shm::create_sealed_memfd;
use super::ssd_render::BUTTON_WIDTH_DP;
use super::tests::wait_until;
use super::tests_wm::{
    WmClient, latest_scene, layer_h, layer_w, make_shm_buf, send_abs_pointer, send_key_chord,
    send_mouse_btn, start_wm_server,
};
use super::wm::SSD_TITLEBAR_HEIGHT;

const KEY_LEFTALT: u16 = 56;
const KEY_LEFTMETA: u16 = 125;

#[test]
fn ssd_three_state_negotiation_buttons_and_fullscreen() {
    let (mut server, backend, _gpu, sock) = start_wm_server("wm_ssd", 1000, 800);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<WmClient>();
    let qh = eq.handle();
    let mut st = WmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();
    let deco_mgr = st.deco_mgr.clone().unwrap();

    // 1. Unbound decoration -> NO SSD titlebar.
    let s1 = comp.create_surface(&qh, ());
    let x1 = wm.get_xdg_surface(&s1, &qh, ());
    let t1 = x1.get_toplevel(&qh, ());
    s1.commit();
    eq.roundtrip(&mut st).unwrap();
    let b1 = make_shm_buf(&shm, &qh, 280, 180, true);
    s1.attach(Some(&b1), 0, 0);
    s1.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 280)
    }));
    assert!(
        !latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    );
    t1.destroy();
    x1.destroy();
    s1.destroy();

    // 2. Explicit ClientSide decoration -> compositor honors CSD, NO SSD titlebar.
    let s2 = comp.create_surface(&qh, ());
    let x2 = wm.get_xdg_surface(&s2, &qh, ());
    let t2 = x2.get_toplevel(&qh, ());
    let d2 = deco_mgr.get_toplevel_decoration(&t2, &qh, ());
    d2.set_mode(zxdg_toplevel_decoration_v1::Mode::ClientSide);
    s2.commit();
    eq.roundtrip(&mut st).unwrap();
    assert_eq!(
        st.deco_modes.last().copied(),
        Some(zxdg_toplevel_decoration_v1::Mode::ClientSide)
    );
    let b2 = make_shm_buf(&shm, &qh, 300, 200, true);
    s2.attach(Some(&b2), 0, 0);
    s2.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 300)
    }));
    assert!(
        !latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    );
    d2.destroy();
    t2.destroy();
    x2.destroy();
    s2.destroy();

    // 3. ServerSide decoration -> draws 32dp SSD titlebar, hides in fullscreen, buttons work.
    let s3 = comp.create_surface(&qh, ());
    let x3 = wm.get_xdg_surface(&s3, &qh, ());
    let t3 = x3.get_toplevel(&qh, ());
    t3.set_title("Hello 窗口".into());
    let d3 = deco_mgr.get_toplevel_decoration(&t3, &qh, ());
    d3.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
    s3.commit();
    eq.roundtrip(&mut st).unwrap();
    assert_eq!(
        st.deco_modes.last().copied(),
        Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
    );
    let b3 = make_shm_buf(&shm, &qh, 400, 300, true);
    s3.attach(Some(&b3), 0, 0);
    s3.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    }));

    // Fullscreen hides SSD titlebar; unset_fullscreen restores it.
    t3.set_fullscreen(None);
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        !latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    }));
    t3.unset_fullscreen();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    }));

    // Click Maximize button on SSD titlebar.
    let tb = latest_scene(&backend)
        .into_iter()
        .find(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
        .unwrap();
    let mid_y = f64::from(tb.dst_top + SSD_TITLEBAR_HEIGHT / 2);
    let max_x = f64::from(tb.dst_right - BUTTON_WIDTH_DP - BUTTON_WIDTH_DP / 2);
    send_abs_pointer(&server, 1000.0, 800.0, max_x, mid_y);
    send_mouse_btn(&server, BTN_LEFT as u16, true);
    send_mouse_btn(&server, BTN_LEFT as u16, false);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures.last().is_some_and(|c| {
            c.states.contains(&(xdg_toplevel::State::Maximized as u32))
                && c.height == 800 - SSD_TITLEBAR_HEIGHT
        })
    }));

    // Commit maximized size and click Close button at top-right corner.
    let b3_max = make_shm_buf(&shm, &qh, 1000, 800 - SSD_TITLEBAR_HEIGHT, true);
    s3.attach(Some(&b3_max), 0, 0);
    s3.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT && l.dst_right == 1000)
    }));
    send_abs_pointer(
        &server,
        1000.0,
        800.0,
        1000.0 - f64::from(BUTTON_WIDTH_DP / 2),
        16.0,
    );
    send_mouse_btn(&server, BTN_LEFT as u16, true);
    send_mouse_btn(&server, BTN_LEFT as u16, false);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.closed_count >= 1
    }));

    server.stop();
}

#[test]
fn fullscreen_z_order_and_direct_scanout_occlusion_culling() {
    let (mut server, backend, gpu_reg, sock) = start_wm_server("wm_fs_cull", 1000, 800);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<WmClient>();
    let qh = eq.handle();
    let mut st = WmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();
    let ls = st.layer_shell.clone().unwrap();
    let dmabuf = st.dmabuf.clone().unwrap();

    // Layer::Background (swaybg) + Layer::Top (waybar 32dp) + Floating window A.
    let bg_s = comp.create_surface(&qh, ());
    let bg = ls.get_layer_surface(
        &bg_s,
        None,
        zwlr_layer_shell_v1::Layer::Background,
        "bg".into(),
        &qh,
        (),
    );
    bg.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Bottom
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
    );
    bg_s.commit();
    let bar_s = comp.create_surface(&qh, ());
    let bar = ls.get_layer_surface(
        &bar_s,
        None,
        zwlr_layer_shell_v1::Layer::Top,
        "bar".into(),
        &qh,
        (),
    );
    bar.set_size(1000, 32);
    bar.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
    );
    bar.set_exclusive_zone(32);
    bar_s.commit();
    eq.roundtrip(&mut st).unwrap();

    let bg_b = make_shm_buf(&shm, &qh, 1000, 800, true);
    bg_s.attach(Some(&bg_b), 0, 0);
    bg_s.commit();
    let bar_b = make_shm_buf(&shm, &qh, 1000, 32, true);
    bar_s.attach(Some(&bar_b), 0, 0);
    bar_s.commit();

    let fl_s = comp.create_surface(&qh, ());
    let fl_x = wm.get_xdg_surface(&fl_s, &qh, ());
    let _fl_t = fl_x.get_toplevel(&qh, ());
    fl_s.commit();
    eq.roundtrip(&mut st).unwrap();
    let fl_b = make_shm_buf(&shm, &qh, 400, 300, true);
    fl_s.attach(Some(&fl_b), 0, 0);
    fl_s.commit();

    // Fullscreen opaque 3D/DMABUF window B covering full 1000x800.
    let cb_3d = 777u32;
    backend.seed_cb(cb_3d);
    let dmabuf_fd = create_sealed_memfd("wm-fs-dmabuf", &[0u8; 64]).unwrap();
    gpu_reg.register_fd(dmabuf_fd.as_fd(), cb_3d).unwrap();
    let params = dmabuf.create_params(&qh, ());
    params.add(dmabuf_fd.as_fd(), 0, 0, 4000, 0, 0);
    let fs_b = params.create_immed(
        1000,
        800,
        DRM_FORMAT_XBGR8888,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );
    let fs_s = comp.create_surface(&qh, ());
    let fs_x = wm.get_xdg_surface(&fs_s, &qh, ());
    let fs_t = fs_x.get_toplevel(&qh, ());
    fs_t.set_fullscreen(None);
    fs_s.commit();
    eq.roundtrip(&mut st).unwrap();
    let opaque_reg = comp.create_region(&qh, ());
    opaque_reg.add(0, 0, 1000, 800);
    fs_s.set_opaque_region(Some(&opaque_reg));
    fs_s.attach(Some(&fs_b), 0, 0);
    fs_s.commit();
    eq.roundtrip(&mut st).unwrap();

    // Occlusion culling collapses bg + waybar + floating A + fullscreen B into 1 DIRECT_SCANOUT layer.
    assert!(wait_until(Duration::from_secs(2), || {
        let layers = latest_scene(&backend);
        layers.len() == 1
            && layers[0].cb_handle == cb_3d
            && layers[0].blend_mode == ROSETTA_BLEND_NONE
            && (layers[0].flags & ROSETTA_LAYER_FLAG_DIRECT_SCANOUT) != 0
    }));

    // Mapping a Layer::Overlay surface appears ABOVE fullscreen B and clears DIRECT_SCANOUT.
    let ov_s = comp.create_surface(&qh, ());
    let ov = ls.get_layer_surface(
        &ov_s,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "osd".into(),
        &qh,
        (),
    );
    ov.set_size(200, 80);
    ov_s.commit();
    eq.roundtrip(&mut st).unwrap();
    let ov_b = make_shm_buf(&shm, &qh, 200, 80, false);
    ov_s.attach(Some(&ov_b), 0, 0);
    ov_s.commit();
    eq.roundtrip(&mut st).unwrap();

    assert!(wait_until(Duration::from_secs(2), || {
        let layers = latest_scene(&backend);
        layers.len() == 2
            && layers[0].cb_handle == cb_3d
            && (layers[0].flags & ROSETTA_LAYER_FLAG_DIRECT_SCANOUT) == 0
            && layer_w(&layers[1]) == 200
    }));

    // Removing the overlay and switching fullscreen surface to an alpha-format buffer (ABGR8888,
    // like glmark2/SDL2 without opaque_region) still hides desktop/waybar beneath a black backdrop
    // in 2 HWC layers (solid black + fullscreen app), never leaking background layers.
    ov.destroy();
    ov_s.destroy();
    fs_s.set_opaque_region(None);
    let fs_alpha = make_shm_buf(&shm, &qh, 1000, 800, false);
    fs_s.attach(Some(&fs_alpha), 0, 0);
    fs_s.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let layers = latest_scene(&backend);
        layers.len() == 2 && layers[0].cb_handle == 0 && layers[1].cb_handle != 0
    }));

    server.stop();
}

#[test]
fn wm_hotkeys_tiling_maximize_minimize_and_alt_tab() {
    let (mut server, backend, _gpu, sock) = start_wm_server("wm_keys", 1000, 800);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<WmClient>();
    let qh = eq.handle();
    let mut st = WmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut st).unwrap();
    let buf = make_shm_buf(&shm, &qh, 400, 300, true);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 400)
    }));

    // Super+Left -> TiledLeft (500x800).
    send_key_chord(&server, Some(KEY_LEFTMETA), KEY_LEFT as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures.last().is_some_and(|c| {
            (c.width, c.height) == (500, 800)
                && c.states.contains(&(xdg_toplevel::State::TiledLeft as u32))
        })
    }));

    // Super+Right -> TiledRight (500x800).
    send_key_chord(&server, Some(KEY_LEFTMETA), KEY_RIGHT as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures.last().is_some_and(|c| {
            (c.width, c.height) == (500, 800)
                && c.states.contains(&(xdg_toplevel::State::TiledRight as u32))
        })
    }));

    // Super+Up -> Maximized (1000x800).
    send_key_chord(&server, Some(KEY_LEFTMETA), KEY_UP as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures.last().is_some_and(|c| {
            (c.width, c.height) == (1000, 800)
                && c.states.contains(&(xdg_toplevel::State::Maximized as u32))
        })
    }));

    // F11 -> Fullscreen (1000x800).
    send_key_chord(&server, None, KEY_F11 as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures
            .last()
            .is_some_and(|c| c.states.contains(&(xdg_toplevel::State::Fullscreen as u32)))
    }));

    // Super+Down -> unfullscreen to saved Floating (400x300).
    send_key_chord(&server, Some(KEY_LEFTMETA), KEY_DOWN as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures
            .last()
            .is_some_and(|c| (c.width, c.height) == (400, 300))
    }));

    // Super+Down on Floating -> Minimize (window disappears from scene).
    send_key_chord(&server, Some(KEY_LEFTMETA), KEY_DOWN as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        !latest_scene(&backend).iter().any(|l| layer_w(l) == 400)
    }));

    // Alt+Tab unminimizes the minimized window.
    send_key_chord(&server, Some(KEY_LEFTALT), KEY_TAB as u16);
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 400)
    }));

    server.stop();
}

#[test]
fn ssd_decoration_destroy_reverts_to_csd() {
    let (mut server, backend, _gpu, sock) = start_wm_server("wm_ssd_destroy", 1000, 800);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<WmClient>();
    let qh = eq.handle();
    let mut st = WmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();
    let deco_mgr = st.deco_mgr.clone().unwrap();

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    let deco = deco_mgr.get_toplevel_decoration(&tl, &qh, ());
    deco.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
    surf.commit();
    eq.roundtrip(&mut st).unwrap();

    let buf = make_shm_buf(&shm, &qh, 400, 300, true);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    }));

    // Destroying the decoration object triggers XdgDecorationHandler::decoration_destroyed and
    // drops the SSD titlebar cleanly back to CSD.
    deco.destroy();
    surf.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let layers = latest_scene(&backend);
        layers.iter().any(|l| layer_w(l) == 400)
            && !layers.iter().any(|l| layer_h(l) == SSD_TITLEBAR_HEIGHT)
    }));

    server.stop();
}

#[test]
fn fullscreen_backdrop_blocks_clicks_to_hidden_windows() {
    use wayland_client::Proxy;
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1, zwlr_layer_surface_v1,
    };

    let (mut server, backend, _gpu, sock) = start_wm_server("wm_fs_backdrop", 1000, 800);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<WmClient>();
    let qh = eq.handle();
    let mut st = WmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();
    let ls_mgr = st.layer_shell.clone().unwrap();
    let _ptr = st.seat.as_ref().unwrap().get_pointer(&qh, ());

    // Map a Layer::Top panel at the top edge (1000x40) and a background floating toplevel.
    let bar_surf = comp.create_surface(&qh, ());
    let bar = ls_mgr.get_layer_surface(
        &bar_surf,
        None,
        zwlr_layer_shell_v1::Layer::Top,
        "bar".into(),
        &qh,
        (),
    );
    bar.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top
            | zwlr_layer_surface_v1::Anchor::Left
            | zwlr_layer_surface_v1::Anchor::Right,
    );
    bar.set_size(0, 40);
    bar_surf.commit();
    eq.roundtrip(&mut st).unwrap();
    let bar_buf = make_shm_buf(&shm, &qh, 1000, 40, true);
    bar_surf.attach(Some(&bar_buf), 0, 0);
    bar_surf.commit();

    let bg_surf = comp.create_surface(&qh, ());
    let bg_xdg = wm.get_xdg_surface(&bg_surf, &qh, ());
    let _bg_tl = bg_xdg.get_toplevel(&qh, ());
    bg_surf.commit();
    eq.roundtrip(&mut st).unwrap();
    let bg_buf = make_shm_buf(&shm, &qh, 600, 500, true);
    bg_surf.attach(Some(&bg_buf), 0, 0);
    bg_surf.commit();

    // Map a smaller 200x200 fullscreen toplevel leaving black bars over the hidden bar & bg window.
    let fs_surf = comp.create_surface(&qh, ());
    let fs_xdg = wm.get_xdg_surface(&fs_surf, &qh, ());
    let fs_tl = fs_xdg.get_toplevel(&qh, ());
    fs_tl.set_fullscreen(None);
    fs_surf.commit();
    eq.roundtrip(&mut st).unwrap();
    let fs_buf = make_shm_buf(&shm, &qh, 200, 200, true);
    fs_surf.attach(Some(&fs_buf), 0, 0);
    fs_surf.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 200)
    }));

    st.entered_surfaces.clear();
    // Click over hidden Layer::Top bar (900, 20) and hidden background window (500, 400).
    send_abs_pointer(&server, 1000.0, 800.0, 900.0, 20.0);
    send_mouse_btn(&server, BTN_LEFT as u16, true);
    send_mouse_btn(&server, BTN_LEFT as u16, false);
    send_abs_pointer(&server, 1000.0, 800.0, 500.0, 400.0);
    send_mouse_btn(&server, BTN_LEFT as u16, true);
    send_mouse_btn(&server, BTN_LEFT as u16, false);
    eq.roundtrip(&mut st).unwrap();

    assert!(
        !st.entered_surfaces.contains(&bar_surf.id())
            && !st.entered_surfaces.contains(&bg_surf.id()),
        "fullscreen black backdrop must not pass clicks through to hidden Layer::Top or windows, got {:?}",
        st.entered_surfaces
    );
    // Moving onto the fullscreen surface itself (100, 100) still hits it normally.
    send_abs_pointer(&server, 1000.0, 800.0, 100.0, 100.0);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.entered_surfaces.contains(&fs_surf.id())
    }));

    server.stop();
}
