//! Host-side Wayland WM integration tests: floating placement/cascading,
//! `xdg_surface.set_window_geometry` + popup anchoring, interactive move/resize anchor stability,
//! and shared test client harness used by `tests_wm_ssd`.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::bridge::DisplayBackend;
use crate::gpu_registry::GpuRegistry;
use crate::pixel::DmabufFormatSet;
use crate::syncobj_registry::SyncobjRegistry;

use super::input_decode::{ABS_MAX, ABS_X, ABS_Y, BTN_LEFT, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT};
use super::shm::create_sealed_memfd;
use super::tests::{MockBackend, MockEvents, push_ev, temp_socket_path, wait_until};
use super::{DisplayConfig, TitlebarFontConfig, WaylandEvents, WaylandServer};

#[derive(Clone, Debug, Default)]
pub(super) struct ConfigureRec {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) states: Vec<u32>,
}

#[derive(Default)]
pub(super) struct WmClient {
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    pub(super) shm: Option<wl_shm::WlShm>,
    pub(super) wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pub(super) deco_mgr: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    pub(super) layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pub(super) dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    pub(super) configures: Vec<ConfigureRec>,
    pub(super) bounds: Vec<(i32, i32)>,
    pub(super) capabilities: Vec<u32>,
    pub(super) deco_modes: Vec<zxdg_toplevel_decoration_v1::Mode>,
    pub(super) closed_count: u32,
    pub(super) popup_rect: Option<(i32, i32, i32, i32)>,
    pub(super) layer_configured: u32,
    pub(super) entered_surfaces: Vec<wayland_client::backend::ObjectId>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for WmClient {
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
                "wl_output" => {
                    let _: wl_output::WlOutput = reg.bind(name, version.min(4), qh, ());
                }
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_seat" => s.seat = Some(reg.bind(name, version.min(9), qh, ())),
                "zxdg_decoration_manager_v1" => s.deco_mgr = Some(reg.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => {
                    s.layer_shell = Some(reg.bind(name, version.min(4), qh, ()));
                }
                "zwp_linux_dmabuf_v1" => s.dmabuf = Some(reg.bind(name, version.min(4), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WmClient {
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WmClient {
    fn event(
        s: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        ev: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let parsed: Vec<u32> = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&c| u32::from_ne_bytes(c))
                    .collect();
                s.configures.push(ConfigureRec {
                    width,
                    height,
                    states: parsed,
                });
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                s.bounds.push((width, height));
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                s.capabilities = capabilities
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&c| u32::from_ne_bytes(c))
                    .collect();
            }
            xdg_toplevel::Event::Close => s.closed_count += 1,
            _ => {}
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for WmClient {
    fn event(
        s: &mut Self,
        _: &xdg_popup::XdgPopup,
        ev: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } = ev
        {
            s.popup_rect = Some((x, y, width, height));
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()> for WmClient {
    fn event(
        s: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        ev: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = ev
            && let Ok(m) = mode.into_result()
        {
            s.deco_modes.push(m);
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for WmClient {
    fn event(
        s: &mut Self,
        ls: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        ev: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = ev {
            ls.ack_configure(serial);
            s.layer_configured += 1;
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WmClient {
    fn event(
        s: &mut Self,
        _: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Enter { surface, .. } = ev {
            use wayland_client::Proxy;
            s.entered_surfaces.push(surface.id());
        }
    }
}

macro_rules! noop_dispatch_wm {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for WmClient {
                fn event(
                    _: &mut Self,
                    _: &$ty,
                    _: <$ty as wayland_client::Proxy>::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {}
            }
        )*
    };
}

noop_dispatch_wm!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    wl_region::WlRegion,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wl_output::WlOutput,
    wl_seat::WlSeat,
    xdg_wm_base::XdgWmBase,
    xdg_positioner::XdgPositioner,
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zwlr_layer_shell_v1::ZwlrLayerShellV1,
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
);

pub(super) fn start_wm_server(
    name: &str,
    w: u32,
    h: u32,
) -> (
    WaylandServer,
    Arc<MockBackend>,
    Arc<GpuRegistry>,
    std::path::PathBuf,
) {
    let sock = temp_socket_path(name);
    let (senders, receivers) = WaylandServer::prepare_channels();
    let backend = Arc::new(MockBackend::new(senders.frame_result_sender()));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let sync_reg = Arc::new(SyncobjRegistry::new());
    let events = Arc::new(MockEvents::default());
    let cfg = DisplayConfig {
        width: w,
        height: h,
        ..DisplayConfig::default()
    };
    let server = WaylandServer::start_with_channels(
        sock.clone(),
        backend.clone() as Arc<dyn DisplayBackend>,
        gpu_reg.clone(),
        sync_reg,
        events as Arc<dyn WaylandEvents>,
        cfg,
        DmabufFormatSet::default(),
        TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);
    (server, backend, gpu_reg, sock)
}

pub(super) fn make_shm_buf(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<WmClient>,
    w: i32,
    h: i32,
    opaque: bool,
) -> wl_buffer::WlBuffer {
    let stride = w * 4;
    let bytes = vec![0x80u8; (stride * h) as usize];
    let fd = create_sealed_memfd("wm-test-shm", &bytes).expect("memfd");
    let pool = shm.create_pool(fd.as_fd(), bytes.len() as i32, qh, ());
    let fmt = if opaque {
        wl_shm::Format::Xrgb8888
    } else {
        wl_shm::Format::Argb8888
    };
    pool.create_buffer(0, w, h, stride, fmt, qh, ())
}

pub(super) fn send_abs_pointer(server: &WaylandServer, lw: f64, lh: f64, x: f64, y: f64) {
    let mut batch = Vec::new();
    push_ev(
        &mut batch,
        EV_ABS,
        ABS_X,
        ((x / lw) * ABS_MAX).round() as i32,
    );
    push_ev(
        &mut batch,
        EV_ABS,
        ABS_Y,
        ((y / lh) * ABS_MAX).round() as i32,
    );
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(batch);
}

pub(super) fn send_mouse_btn(server: &WaylandServer, btn: u16, pressed: bool) {
    let mut batch = Vec::new();
    push_ev(&mut batch, EV_KEY, btn, i32::from(pressed));
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(batch);
}

pub(super) fn send_key_chord(server: &WaylandServer, modifier: Option<u16>, key: u16) {
    let mut batch = Vec::new();
    if let Some(m) = modifier {
        push_ev(&mut batch, EV_KEY, m, 1);
        push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    }
    push_ev(&mut batch, EV_KEY, key, 1);
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut batch, EV_KEY, key, 0);
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    if let Some(m) = modifier {
        push_ev(&mut batch, EV_KEY, m, 0);
        push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    }
    server.send_input_events(batch);
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LayerSnap {
    pub(super) cb_handle: u32,
    pub(super) dst_left: i32,
    pub(super) dst_top: i32,
    pub(super) dst_right: i32,
    pub(super) dst_bottom: i32,
    pub(super) blend_mode: i32,
    pub(super) flags: u32,
}

pub(super) fn latest_scene(backend: &MockBackend) -> Vec<LayerSnap> {
    backend
        .scenes
        .lock()
        .unwrap()
        .last()
        .map(|(_, layers)| {
            layers
                .iter()
                .map(|l| LayerSnap {
                    cb_handle: l.cb_handle,
                    dst_left: l.dst_left,
                    dst_top: l.dst_top,
                    dst_right: l.dst_right,
                    dst_bottom: l.dst_bottom,
                    blend_mode: l.blend_mode,
                    flags: l.flags,
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn layer_w(l: &LayerSnap) -> i32 {
    l.dst_right - l.dst_left
}

pub(super) fn layer_h(l: &LayerSnap) -> i32 {
    l.dst_bottom - l.dst_top
}

#[test]
fn floating_placement_cascade_and_window_geometry_popup() {
    let (mut server, backend, _gpu, sock) = start_wm_server("wm_place", 1000, 800);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<WmClient>();
    let qh = eq.handle();
    let mut st = WmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();

    // Window A: CSD shadow margin (10, 12) around 300x200 content geometry inside 320x224 buffer.
    let s1 = comp.create_surface(&qh, ());
    let x1 = wm.get_xdg_surface(&s1, &qh, ());
    let _t1 = x1.get_toplevel(&qh, ());
    s1.commit();
    eq.roundtrip(&mut st).unwrap();

    let init = st.configures.last().expect("initial configure");
    assert_eq!((init.width, init.height), (0, 0));
    assert!(
        init.states
            .contains(&(xdg_toplevel::State::Activated as u32))
    );
    assert_eq!(st.bounds.last().copied(), Some((1000, 800)));
    assert!(
        st.capabilities
            .contains(&(xdg_toplevel::WmCapabilities::Maximize as u32))
    );
    assert!(
        st.capabilities
            .contains(&(xdg_toplevel::WmCapabilities::Minimize as u32))
    );

    let b1 = make_shm_buf(&shm, &qh, 320, 224, false);
    x1.set_window_geometry(10, 12, 300, 200);
    s1.attach(Some(&b1), 0, 0);
    s1.commit();
    eq.roundtrip(&mut st).unwrap();

    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 320)
    }));
    let layer_a = latest_scene(&backend)
        .into_iter()
        .find(|l| layer_w(l) == 320)
        .unwrap();
    assert_eq!((layer_a.dst_left, layer_a.dst_top), (340, 288));

    // Popup anchored at (20, 30) relative to Window A's window geometry (350, 300) -> (370, 330).
    let pos = wm.create_positioner(&qh, ());
    pos.set_size(120, 60);
    pos.set_anchor_rect(20, 30, 1, 1);
    pos.set_anchor(xdg_positioner::Anchor::TopLeft);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    let ps = comp.create_surface(&qh, ());
    let px = wm.get_xdg_surface(&ps, &qh, ());
    let _popup = px.get_popup(Some(&x1), &pos, &qh, ());
    ps.commit();
    eq.roundtrip(&mut st).unwrap();
    let pb = make_shm_buf(&shm, &qh, 120, 60, false);
    ps.attach(Some(&pb), 0, 0);
    ps.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 120)
    }));
    let layer_p = latest_scene(&backend)
        .into_iter()
        .find(|l| layer_w(l) == 120)
        .unwrap();
    assert_eq!((layer_p.dst_left, layer_p.dst_top), (370, 330));

    // Window B (300x200, no geometry offset) cascades (+32, +32) from Window A -> (382, 332).
    let s2 = comp.create_surface(&qh, ());
    let x2 = wm.get_xdg_surface(&s2, &qh, ());
    let _t2 = x2.get_toplevel(&qh, ());
    s2.commit();
    eq.roundtrip(&mut st).unwrap();
    let b2 = make_shm_buf(&shm, &qh, 300, 200, true);
    s2.attach(Some(&b2), 0, 0);
    s2.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend).iter().any(|l| layer_w(l) == 300)
    }));
    let layer_b = latest_scene(&backend)
        .into_iter()
        .find(|l| layer_w(l) == 300)
        .unwrap();
    assert_eq!((layer_b.dst_left, layer_b.dst_top), (382, 332));

    server.stop();
}

#[test]
fn interactive_move_and_top_left_resize_anchor_stability() {
    let (mut server, backend, _gpu, sock) = start_wm_server("wm_grab", 1000, 800);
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

    let buf1 = make_shm_buf(&shm, &qh, 400, 300, true);
    surf.attach(Some(&buf1), 0, 0);
    surf.commit();
    eq.roundtrip(&mut st).unwrap();

    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| layer_w(l) == 400 && layer_h(l) == 300)
    }));
    let initial = latest_scene(&backend)
        .into_iter()
        .find(|l| layer_w(l) == 400 && layer_h(l) == 300)
        .unwrap();
    assert_eq!((initial.dst_left, initial.dst_top), (300, 266));

    // Drag SSD titlebar by (+40, +25) -> window origin moves to (340, 291).
    send_abs_pointer(&server, 1000.0, 800.0, 400.0, 250.0);
    send_mouse_btn(&server, BTN_LEFT as u16, true);
    send_abs_pointer(&server, 1000.0, 800.0, 440.0, 275.0);
    send_mouse_btn(&server, BTN_LEFT as u16, false);
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| l.dst_left == 340 && l.dst_top == 291 && layer_h(l) == 300)
    }));

    // Grab invisible 8dp top-left resize border at (338, 257), drag (+50, +30) -> (350x270).
    let before_cfgs = st.configures.len();
    send_abs_pointer(&server, 1000.0, 800.0, 338.0, 257.0);
    send_mouse_btn(&server, BTN_LEFT as u16, true);
    send_abs_pointer(&server, 1000.0, 800.0, 388.0, 287.0);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut st);
        st.configures.len() > before_cfgs
            && st
                .configures
                .last()
                .is_some_and(|c| c.width == 350 && c.height == 270)
    }));
    send_mouse_btn(&server, BTN_LEFT as u16, false);

    // Client commits the acked 350x270 buffer -> opposite edges stay pinned at right=740, bottom=591.
    let buf2 = make_shm_buf(&shm, &qh, 350, 270, true);
    surf.attach(Some(&buf2), 0, 0);
    surf.commit();
    eq.roundtrip(&mut st).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        latest_scene(&backend)
            .iter()
            .any(|l| layer_w(l) == 350 && layer_h(l) == 270)
    }));
    let resized = latest_scene(&backend)
        .into_iter()
        .find(|l| layer_w(l) == 350 && layer_h(l) == 270)
        .unwrap();
    assert_eq!(
        (
            resized.dst_left,
            resized.dst_top,
            resized.dst_right,
            resized.dst_bottom
        ),
        (390, 321, 740, 591)
    );

    server.stop();
}
