//! Targeted regression tests for SHM backend upload failure preservation, `wp_viewport` +
//! `buffer_transform` source cropping, `Exclusive` layer focus restoration & dynamic reconfigure,
//! `Layer::Top` popup Z-order, superseded `wp_presentation` feedback discard, and SSD fullscreen
//! exit clamping.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::bridge::DisplayBackend;
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DmabufFormatSet, PixelRect};
use crate::syncobj_registry::SyncobjRegistry;

use super::shm::create_sealed_memfd;
use super::tests::{MockBackend, MockEvents, temp_socket_path, wait_until};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[derive(Default)]
struct RegClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    presentation: Option<wp_presentation::WpPresentation>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    deco_mgr: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    data_dev_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    layer_configs: Vec<(u32, u32)>,
    kbd_entered: Vec<wayland_client::backend::ObjectId>,
    feedback_discarded: u32,
    clip_payload: Option<Vec<u8>>,
    clip_sent: bool,
    selection_offer: Option<wl_data_offer::WlDataOffer>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for RegClient {
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_shm" => s.shm = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wp_viewporter" => s.viewporter = Some(reg.bind(name, 1, qh, ())),
                "wp_presentation" => s.presentation = Some(reg.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => {
                    s.layer_shell = Some(reg.bind(name, version.min(4), qh, ()));
                }
                "zxdg_decoration_manager_v1" => s.deco_mgr = Some(reg.bind(name, 1, qh, ())),
                "wl_seat" => s.seat = Some(reg.bind(name, version.min(9), qh, ())),
                "wl_data_device_manager" => {
                    s.data_dev_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for RegClient {
    fn event(
        _: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for RegClient {
    fn event(
        s: &mut Self,
        ls: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        ev: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = ev
        {
            ls.ack_configure(serial);
            s.layer_configs.push((width, height));
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for RegClient {
    fn event(
        s: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Enter { surface, .. } = ev {
            s.kbd_entered.push(surface.id());
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, ()> for RegClient {
    fn event(
        s: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        ev: wp_presentation_feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation_feedback::Event::Discarded = ev {
            s.feedback_discarded += 1;
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for RegClient {
    fn event(
        s: &mut Self,
        _: &wl_data_source::WlDataSource,
        ev: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_source::Event::Send { fd, .. } = ev {
            if let Some(payload) = &s.clip_payload {
                let mut f = std::fs::File::from(fd);
                let _ = f.write_all(payload);
            }
            s.clip_sent = true;
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for RegClient {
    fn event(
        s: &mut Self,
        _: &wl_data_device::WlDataDevice,
        ev: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = ev {
            s.selection_offer = id;
        }
    }

    wayland_client::event_created_child!(RegClient, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

macro_rules! noop {
    ($($t:ty),+ $(,)?) => {$(
        impl Dispatch<$t, ()> for RegClient {
            fn event(
                _: &mut Self,
                _: &$t,
                _: <$t as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {}
        }
    )+};
}

noop!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wp_viewporter::WpViewporter,
    wp_viewport::WpViewport,
    wp_presentation::WpPresentation,
    xdg_wm_base::XdgWmBase,
    xdg_toplevel::XdgToplevel,
    xdg_popup::XdgPopup,
    xdg_positioner::XdgPositioner,
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
    wl_seat::WlSeat,
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer,
);

fn start_reg_server(
    tag: &str,
) -> (
    std::path::PathBuf,
    WaylandServer,
    Arc<MockBackend>,
    Arc<MockEvents>,
) {
    let sock = temp_socket_path(tag);
    let (senders, receivers) = WaylandServer::prepare_channels();
    let backend = Arc::new(MockBackend::new(senders.frame_result_sender()));
    let events = Arc::new(MockEvents::default());
    let server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::new(GpuRegistry::new()),
        Arc::new(SyncobjRegistry::new()),
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        DisplayConfig {
            width: 800,
            height: 600,
            ..DisplayConfig::default()
        },
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);
    (sock, server, backend, events)
}

#[test]
fn shm_backend_upload_error_keeps_previous_slot_and_transform_viewport_crop() {
    let (sock, mut server, backend, _) = start_reg_server("shm_err_vp");
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<RegClient>();
    let qh = eq.handle();
    let mut cs = RegClient::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let shm = cs.shm.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let vp_mgr = cs.viewporter.as_ref().unwrap().clone();
    let pres = cs.presentation.as_ref().unwrap().clone();

    let surf = comp.create_surface(&qh, ());
    let xdg_s = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg_s.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let size = 200 * 100 * 4;
    let fd = create_sealed_memfd("shm-err-vp", &vec![0x55u8; size]).unwrap();
    let pool = shm.create_pool(fd.as_fd(), size as i32, &qh, ());
    let buf = pool.create_buffer(0, 200, 100, 200 * 4, wl_shm::Format::Argb8888, &qh, ());

    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(0, 0, 200, 100);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let slot0 = backend.uploads.lock().unwrap()[0].0;

    // Backend upload error must keep slot0 active instead of exposing an uninitialized slot1.
    backend.fail_next_upload.store(true, Ordering::SeqCst);
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(10, 10, 20, 20);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let active_cb = backend
        .scenes
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .iter()
        .find(|l| l.cb_handle != 0)
        .unwrap()
        .cb_handle;
    assert_eq!(active_cb, slot0);

    // ROT_90 + wp_viewport.set_source(0, 0, 50, 100) + logical wl_surface.damage:
    // Logical damage falls back to full 200x100 upload; source crop maps to [0..100] x [50..100].
    let vp = vp_mgr.get_viewport(&surf, &qh, ());
    vp.set_source(0.0, 0.0, 50.0, 100.0);
    vp.set_destination(50, 100);
    surf.set_buffer_transform(wl_output::Transform::_90);
    surf.attach(Some(&buf), 0, 0);
    surf.damage(0, 0, 10, 10);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let last_upload = *backend.uploads.lock().unwrap().last().unwrap();
    assert_eq!(
        last_upload.1,
        PixelRect {
            x: 0,
            y: 0,
            width: 200,
            height: 100,
        }
    );
    let scenes = backend.scenes.lock().unwrap();
    let layer = scenes
        .last()
        .unwrap()
        .1
        .iter()
        .find(|l| l.cb_handle != 0)
        .expect("textured layer");
    assert!((layer.src_left - 0.0).abs() < 1e-2);
    assert!((layer.src_right - 100.0).abs() < 1e-2);
    assert!((layer.src_top - 50.0).abs() < 1e-2);
    assert!((layer.src_bottom - 100.0).abs() < 1e-2);
    drop(scenes);

    // Presentation feedback committed while hidden must be immediately discarded.
    server.set_visibility(false);
    let _fb = pres.feedback(&surf, &qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(cs.feedback_discarded, 1);

    server.stop();
}

#[test]
fn exclusive_layer_focus_restore_reconfigure_top_popup_zorder_and_ssd_fullscreen_exit() {
    let (sock, mut server, backend, _) = start_reg_server("layer_ssd_fs");
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<RegClient>();
    let qh = eq.handle();
    let mut cs = RegClient::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let shm = cs.shm.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let layer_shell = cs.layer_shell.as_ref().unwrap().clone();
    let deco_mgr = cs.deco_mgr.as_ref().unwrap().clone();
    let seat = cs.seat.as_ref().unwrap().clone();
    let _kbd = seat.get_keyboard(&qh, ());

    // 1. SSD toplevel starting in fullscreen then unfullscreen: titlebar top must be >= 0.
    let tl_surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&tl_surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    let _deco = deco_mgr.get_toplevel_decoration(&tl, &qh, ());
    tl.set_fullscreen(None);
    tl_surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let size = 800 * 600 * 4;
    let fd = create_sealed_memfd("fs-ssd", &vec![0x77u8; size]).unwrap();
    let pool = shm.create_pool(fd.as_fd(), size as i32, &qh, ());
    let full_buf = pool.create_buffer(0, 800, 600, 800 * 4, wl_shm::Format::Xrgb8888, &qh, ());
    tl_surf.attach(Some(&full_buf), 0, 0);
    tl_surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    tl.unset_fullscreen();
    eq.roundtrip(&mut cs).unwrap();
    {
        let scenes = backend.scenes.lock().unwrap();
        let titlebar = scenes
            .last()
            .unwrap()
            .1
            .iter()
            .find(|l| l.dst_bottom - l.dst_top == super::wm::SSD_TITLEBAR_HEIGHT)
            .expect("SSD titlebar layer after exiting fullscreen");
        assert!(
            titlebar.dst_top >= 0,
            "SSD titlebar top clipped above screen: {}",
            titlebar.dst_top
        );
    }

    // 2. Layer::Top panel + child xdg_popup must render popup ABOVE the Top panel.
    let bar_surf = comp.create_surface(&qh, ());
    let bar = layer_shell.get_layer_surface(
        &bar_surf,
        None,
        zwlr_layer_shell_v1::Layer::Top,
        "bar".into(),
        &qh,
        (),
    );
    bar.set_anchor(zwlr_layer_surface_v1::Anchor::Top);
    bar.set_size(800, 40);
    bar_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let bar_buf = pool.create_buffer(0, 800, 40, 800 * 4, wl_shm::Format::Argb8888, &qh, ());
    bar_surf.attach(Some(&bar_buf), 0, 0);
    bar_surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let pos = wm.create_positioner(&qh, ());
    pos.set_size(120, 80);
    pos.set_anchor_rect(10, 0, 40, 40);
    let pop_surf = comp.create_surface(&qh, ());
    let pop_xdg = wm.get_xdg_surface(&pop_surf, &qh, ());
    let pop = pop_xdg.get_popup(None, &pos, &qh, ());
    bar.get_popup(&pop);
    pop_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let pop_buf = pool.create_buffer(0, 120, 80, 120 * 4, wl_shm::Format::Argb8888, &qh, ());
    pop_surf.attach(Some(&pop_buf), 0, 0);
    pop_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    {
        let scenes = backend.scenes.lock().unwrap();
        let layers = &scenes.last().unwrap().1;
        let bar_idx = layers
            .iter()
            .position(|l| l.dst_right - l.dst_left == 800 && l.dst_bottom - l.dst_top == 40)
            .expect("top bar layer");
        let pop_idx = layers
            .iter()
            .position(|l| l.dst_right - l.dst_left == 120 && l.dst_bottom - l.dst_top == 80)
            .expect("top bar popup layer");
        assert!(
            pop_idx > bar_idx,
            "Layer::Top popup (idx={pop_idx}) must render above Layer::Top panel (idx={bar_idx})"
        );
    }
    pop.destroy();
    pop_xdg.destroy();
    pop_surf.destroy();
    bar.destroy();
    bar_surf.destroy();

    // 3. Exclusive layer steals focus, dynamically reconfigures on set_size, and restores focus.
    let ls_surf = comp.create_surface(&qh, ());
    let ls = layer_shell.get_layer_surface(
        &ls_surf,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "launcher".into(),
        &qh,
        (),
    );
    ls.set_size(300, 120);
    ls.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
    ls_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(cs.layer_configs.last(), Some(&(300, 120)));

    let ls_buf = pool.create_buffer(0, 300, 120, 300 * 4, wl_shm::Format::Argb8888, &qh, ());
    ls_surf.attach(Some(&ls_buf), 0, 0);
    ls_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(cs.kbd_entered.last(), Some(&ls_surf.id()));

    ls.set_size(300, 220);
    ls_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(cs.layer_configs.last(), Some(&(300, 220)));

    ls.destroy();
    ls_surf.destroy();
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(
        cs.kbd_entered.last(),
        Some(&tl_surf.id()),
        "destroying Exclusive layer surface must restore keyboard focus to focused toplevel"
    );

    server.stop();
}

fn connect_and_map_clip_client(
    sock: &std::path::Path,
    tag: &str,
    payload: Option<Vec<u8>>,
) -> (
    Connection,
    wayland_client::EventQueue<RegClient>,
    RegClient,
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_device::WlDataDevice,
) {
    let conn = Connection::from_socket(UnixStream::connect(sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<RegClient>();
    let qh = eq.handle();
    let mut cs = RegClient {
        clip_payload: payload,
        ..RegClient::default()
    };
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let shm = cs.shm.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let seat = cs.seat.as_ref().unwrap().clone();
    let ddm = cs.data_dev_mgr.as_ref().unwrap().clone();
    let _kbd = seat.get_keyboard(&qh, ());
    let dev = ddm.get_data_device(&seat, &qh, ());

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let fd = create_sealed_memfd(tag, &[0xAAu8; 64 * 64 * 4]).unwrap();
    let pool = shm.create_pool(fd.as_fd(), 64 * 64 * 4, &qh, ());
    let buf = pool.create_buffer(0, 64, 64, 64 * 4, wl_shm::Format::Xrgb8888, &qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    (conn, eq, cs, ddm, dev)
}

#[test]
fn clipboard_source_exiting_immediately_after_write_still_promotes_fallback() {
    let (sock, mut server, _, events) = start_reg_server("clip_exit_race");

    // Client A maps a window, sets clipboard selection, writes payload on Send, and disconnects
    // immediately (exercising disconnect vs pipe EOF ordering).
    {
        let (_conn_a, mut eq_a, mut cs_a, ddm, dev) =
            connect_and_map_clip_client(&sock, "clip-a", Some(b"ephemeral-copy".to_vec()));
        let qh_a = eq_a.handle();
        let src = ddm.create_data_source(&qh_a, ());
        src.offer("text/plain;charset=utf-8".into());
        dev.set_selection(Some(&src), 1);
        assert!(wait_until(Duration::from_secs(2), || {
            let _ = eq_a.roundtrip(&mut cs_a);
            cs_a.clip_sent
        }));
    }

    // Client B connects after Client A has disconnected and must still receive the promoted offer.
    let (_conn_b, mut eq_b, mut cs_b, _, _) = connect_and_map_clip_client(&sock, "clip-b", None);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq_b.roundtrip(&mut cs_b);
        cs_b.selection_offer.is_some()
    }));
    let offer = cs_b.selection_offer.take().unwrap();
    let (rfd, wfd) = rustix::pipe::pipe().unwrap();
    offer.receive("text/plain;charset=utf-8".into(), wfd.as_fd());
    drop(wfd);
    eq_b.roundtrip(&mut cs_b).unwrap();
    let mut pasted = String::new();
    std::fs::File::from(rfd)
        .read_to_string(&mut pasted)
        .unwrap();
    assert_eq!(pasted, "ephemeral-copy");
    assert_eq!(
        events
            .clipboard
            .lock()
            .unwrap()
            .as_ref()
            .map(|(_, d)| d.as_slice()),
        Some(b"ephemeral-copy".as_slice())
    );

    server.stop();
}
