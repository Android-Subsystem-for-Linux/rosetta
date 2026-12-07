//! Host-side Wayland protocol integration tests for the 4 new desktop-WM protocols:
//! `zwlr_foreign_toplevel_manager_v1` (v3), `ext_foreign_toplevel_list_v1` (v1),
//! `zwp_primary_selection_device_manager_v1` (v1), and `xdg_wm_dialog_v1` (v1).

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
    zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
};
use wayland_protocols::xdg::dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1, zwlr_foreign_toplevel_manager_v1,
};

use crate::bridge::DisplayBackend;
use crate::gpu_registry::GpuRegistry;
use crate::pixel::DmabufFormatSet;
use crate::syncobj_registry::SyncobjRegistry;

use super::buffer::create_sealed_memfd;
use super::input_decode::{ABS_MAX, ABS_X, ABS_Y, BTN_LEFT, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT};
use super::ssd_render::TitlebarFontConfig;
use super::tests::{MockBackend, MockEvents, push_ev, temp_socket_path, wait_until};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[derive(Default)]
struct ProtoClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    dialog_mgr: Option<xdg_wm_dialog_v1::XdgWmDialogV1>,
    wlr_mgr: Option<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1>,
    ext_list: Option<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1>,
    ps_mgr: Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    wlr_handles: Vec<zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1>,
    wlr_title: String,
    wlr_app_id: String,
    wlr_states: Vec<u32>,
    wlr_output_entered: bool,
    wlr_done_count: u32,
    wlr_closed: bool,
    ext_handles: Vec<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1>,
    ext_identifier: String,
    ext_title: String,
    ext_app_id: String,
    ext_closed: bool,
    ps_offer: Option<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
    ps_send_payload: Option<Vec<u8>>,
    toplevel_states: Vec<Vec<u32>>,
    toplevel_closed: u32,
    kbd_entered: Vec<u32>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ProtoClient {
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
                "xdg_wm_dialog_v1" => s.dialog_mgr = Some(reg.bind(name, 1, qh, ())),
                "zwlr_foreign_toplevel_manager_v1" => {
                    s.wlr_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    s.ext_list = Some(reg.bind(name, 1, qh, ()));
                }
                "zwp_primary_selection_device_manager_v1" => {
                    s.ps_mgr = Some(reg.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ProtoClient {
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        ev: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            xdg_toplevel::Event::Configure { states, .. } => {
                let parsed = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&c| u32::from_ne_bytes(c))
                    .collect();
                s.toplevel_states.push(parsed);
            }
            xdg_toplevel::Event::Close => s.toplevel_closed += 1,
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Enter { surface, .. } = ev {
            use wayland_client::Proxy;
            s.kbd_entered.push(surface.id().protocol_id());
        }
    }
}

impl Dispatch<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
        ev: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = ev {
            s.wlr_handles.push(toplevel);
        }
    }

    wayland_client::event_created_child!(ProtoClient, zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
        ev: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => s.wlr_title = title,
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => s.wlr_app_id = app_id,
            zwlr_foreign_toplevel_handle_v1::Event::OutputEnter { .. } => {
                s.wlr_output_entered = true;
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state } => {
                s.wlr_states = state
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&c| u32::from_ne_bytes(c))
                    .collect();
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => s.wlr_done_count += 1,
            zwlr_foreign_toplevel_handle_v1::Event::Closed => s.wlr_closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
        ev: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            s.ext_handles.push(toplevel);
        }
    }

    wayland_client::event_created_child!(ProtoClient, ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
        ev: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                s.ext_identifier = identifier;
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => s.ext_title = title,
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => s.ext_app_id = app_id,
            ext_foreign_toplevel_handle_v1::Event::Closed => s.ext_closed = true,
            _ => {}
        }
    }
}

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        ev: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_device_v1::Event::Selection { id } = ev {
            s.ps_offer = id;
        }
    }

    wayland_client::event_created_child!(ProtoClient, zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()),
    ]);
}

impl Dispatch<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, ()> for ProtoClient {
    fn event(
        s: &mut Self,
        _: &zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        ev: zwp_primary_selection_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_source_v1::Event::Send { fd, .. } = ev
            && let Some(payload) = &s.ps_send_payload
        {
            let mut file = std::fs::File::from(fd);
            let _ = file.write_all(payload);
        }
    }
}

macro_rules! noop_dispatch_proto {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for ProtoClient {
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

noop_dispatch_proto!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wl_output::WlOutput,
    wl_seat::WlSeat,
    xdg_wm_base::XdgWmBase,
    xdg_wm_dialog_v1::XdgWmDialogV1,
    xdg_dialog_v1::XdgDialogV1,
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
);

fn start_proto_server(name: &str) -> (WaylandServer, std::path::PathBuf) {
    let sock = temp_socket_path(name);
    let (senders, receivers) = WaylandServer::prepare_channels();
    let backend = Arc::new(MockBackend::new(senders.frame_result_sender()));
    let cfg = DisplayConfig {
        width: 1000,
        height: 800,
        ..DisplayConfig::default()
    };
    let server = WaylandServer::start_with_channels(
        sock.clone(),
        backend as Arc<dyn DisplayBackend>,
        Arc::new(GpuRegistry::new()),
        Arc::new(SyncobjRegistry::new()),
        Arc::new(MockEvents::default()) as Arc<dyn WaylandEvents>,
        cfg,
        DmabufFormatSet::default(),
        TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start server");
    server.set_visibility(true);
    (server, sock)
}

fn attach_shm_and_commit(
    shm: &wl_shm::WlShm,
    surf: &wl_surface::WlSurface,
    qh: &QueueHandle<ProtoClient>,
    w: i32,
    h: i32,
) -> wl_buffer::WlBuffer {
    let stride = w * 4;
    let bytes = vec![0x99u8; (stride * h) as usize];
    let fd = create_sealed_memfd("proto-shm", &bytes).unwrap();
    let pool = shm.create_pool(fd.as_fd(), bytes.len() as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, stride, wl_shm::Format::Xrgb8888, qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    buf
}

#[test]
fn foreign_toplevel_wlr_and_ext_lifecycle_and_actions() {
    let (mut server, sock) = start_proto_server("wm_foreign");

    // Client 1: application window.
    let c1 = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq1 = c1.new_event_queue::<ProtoClient>();
    let qh1 = eq1.handle();
    let mut st1 = ProtoClient::default();
    let _r1 = c1.display().get_registry(&qh1, ());
    eq1.roundtrip(&mut st1).unwrap();

    let s1 = st1.compositor.as_ref().unwrap().create_surface(&qh1, ());
    let x1 = st1.wm_base.as_ref().unwrap().get_xdg_surface(&s1, &qh1, ());
    let t1 = x1.get_toplevel(&qh1, ());
    t1.set_title("Foot 终端".into());
    t1.set_app_id("foot".into());
    s1.commit();
    eq1.roundtrip(&mut st1).unwrap();
    let _b1 = attach_shm_and_commit(st1.shm.as_ref().unwrap(), &s1, &qh1, 400, 300);
    eq1.roundtrip(&mut st1).unwrap();

    // Client 2: taskbar (Waybar) binding wlr + ext foreign toplevel protocols.
    let c2 = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq2 = c2.new_event_queue::<ProtoClient>();
    let qh2 = eq2.handle();
    let mut st2 = ProtoClient::default();
    let _r2 = c2.display().get_registry(&qh2, ());
    eq2.roundtrip(&mut st2).unwrap();
    eq2.roundtrip(&mut st2).unwrap();

    assert_eq!(st2.wlr_handles.len(), 1);
    assert_eq!(st2.wlr_title, "Foot 终端");
    assert_eq!(st2.wlr_app_id, "foot");
    assert!(st2.wlr_output_entered);
    assert!(
        st2.wlr_states
            .contains(&(zwlr_foreign_toplevel_handle_v1::State::Activated as u32))
    );
    assert!(st2.wlr_done_count >= 1);

    assert_eq!(st2.ext_handles.len(), 1);
    assert!(!st2.ext_identifier.is_empty());
    assert_eq!(st2.ext_title, "Foot 终端");
    assert_eq!(st2.ext_app_id, "foot");

    // Taskbar triggers maximize, minimize, activate, and close.
    let handle = st2.wlr_handles[0].clone();
    handle.set_maximized();
    eq2.roundtrip(&mut st2).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq1.roundtrip(&mut st1);
        st1.toplevel_states
            .last()
            .is_some_and(|st| st.contains(&(xdg_toplevel::State::Maximized as u32)))
    }));

    handle.set_minimized();
    eq2.roundtrip(&mut st2).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq2.roundtrip(&mut st2);
        st2.wlr_states
            .contains(&(zwlr_foreign_toplevel_handle_v1::State::Minimized as u32))
    }));

    handle.activate(st2.seat.as_ref().unwrap());
    eq2.roundtrip(&mut st2).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq2.roundtrip(&mut st2);
        st2.wlr_states
            .contains(&(zwlr_foreign_toplevel_handle_v1::State::Activated as u32))
            && !st2
                .wlr_states
                .contains(&(zwlr_foreign_toplevel_handle_v1::State::Minimized as u32))
    }));

    handle.close();
    eq2.roundtrip(&mut st2).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq1.roundtrip(&mut st1);
        st1.toplevel_closed >= 1
    }));

    // Destroy app window -> both wlr and ext handles emit `closed`.
    t1.destroy();
    x1.destroy();
    s1.destroy();
    eq1.roundtrip(&mut st1).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq2.roundtrip(&mut st2);
        st2.wlr_closed && st2.ext_closed
    }));

    server.stop();
}

#[test]
fn primary_selection_cross_client_pipe_transfer() {
    let (mut server, sock) = start_proto_server("wm_primary_sel");

    let c1 = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq1 = c1.new_event_queue::<ProtoClient>();
    let qh1 = eq1.handle();
    let mut st1 = ProtoClient {
        ps_send_payload: Some(b"middle-click-paste".to_vec()),
        ..Default::default()
    };
    let _r1 = c1.display().get_registry(&qh1, ());
    eq1.roundtrip(&mut st1).unwrap();

    // Client 1 maps window (focused) and claims primary selection.
    let s1 = st1.compositor.as_ref().unwrap().create_surface(&qh1, ());
    let x1 = st1.wm_base.as_ref().unwrap().get_xdg_surface(&s1, &qh1, ());
    let _t1 = x1.get_toplevel(&qh1, ());
    s1.commit();
    eq1.roundtrip(&mut st1).unwrap();
    let _b1 = attach_shm_and_commit(st1.shm.as_ref().unwrap(), &s1, &qh1, 300, 200);
    let dev1 = st1
        .ps_mgr
        .as_ref()
        .unwrap()
        .get_device(st1.seat.as_ref().unwrap(), &qh1, ());
    let src1 = st1.ps_mgr.as_ref().unwrap().create_source(&qh1, ());
    src1.offer("text/plain;charset=utf-8".into());
    dev1.set_selection(Some(&src1), 1);
    eq1.roundtrip(&mut st1).unwrap();

    // Client 2 binds primary selection and maps a window (taking focus -> receives offer).
    let c2 = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq2 = c2.new_event_queue::<ProtoClient>();
    let qh2 = eq2.handle();
    let mut st2 = ProtoClient::default();
    let _r2 = c2.display().get_registry(&qh2, ());
    eq2.roundtrip(&mut st2).unwrap();
    let _dev2 = st2
        .ps_mgr
        .as_ref()
        .unwrap()
        .get_device(st2.seat.as_ref().unwrap(), &qh2, ());
    let s2 = st2.compositor.as_ref().unwrap().create_surface(&qh2, ());
    let x2 = st2.wm_base.as_ref().unwrap().get_xdg_surface(&s2, &qh2, ());
    let _t2 = x2.get_toplevel(&qh2, ());
    s2.commit();
    eq2.roundtrip(&mut st2).unwrap();
    let _b2 = attach_shm_and_commit(st2.shm.as_ref().unwrap(), &s2, &qh2, 300, 200);
    eq2.roundtrip(&mut st2).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq2.roundtrip(&mut st2);
        st2.ps_offer.is_some()
    }));

    // Client 2 requests pipe transfer; Client 1 responds; Client 2 reads payload.
    let (read_fd, write_fd): (OwnedFd, OwnedFd) = rustix::pipe::pipe().unwrap();
    st2.ps_offer
        .as_ref()
        .unwrap()
        .receive("text/plain;charset=utf-8".into(), write_fd.as_fd());
    drop(write_fd);
    eq2.flush().unwrap();
    eq1.roundtrip(&mut st1).unwrap();

    let mut received = String::new();
    std::fs::File::from(read_fd)
        .read_to_string(&mut received)
        .unwrap();
    assert_eq!(received, "middle-click-paste");

    server.stop();
}

#[test]
fn xdg_dialog_v1_modal_redirects_focus_from_parent() {
    use wayland_client::Proxy;
    let (mut server, sock) = start_proto_server("wm_modal");
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<ProtoClient>();
    let qh = eq.handle();
    let mut st = ProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut st).unwrap();

    let comp = st.compositor.clone().unwrap();
    let shm = st.shm.clone().unwrap();
    let wm = st.wm_base.clone().unwrap();
    let _kbd = st.seat.as_ref().unwrap().get_keyboard(&qh, ());

    // Parent window P (600x400) centered at (200, 200).
    let ps = comp.create_surface(&qh, ());
    let px = wm.get_xdg_surface(&ps, &qh, ());
    let pt = px.get_toplevel(&qh, ());
    ps.commit();
    eq.roundtrip(&mut st).unwrap();
    let _pb = attach_shm_and_commit(&shm, &ps, &qh, 600, 400);
    eq.roundtrip(&mut st).unwrap();

    // Modal child dialog C (200x120) centered on P -> (400, 340).
    let cs = comp.create_surface(&qh, ());
    let cx = wm.get_xdg_surface(&cs, &qh, ());
    let ct = cx.get_toplevel(&qh, ());
    ct.set_parent(Some(&pt));
    let dlg = st.dialog_mgr.as_ref().unwrap().get_xdg_dialog(&ct, &qh, ());
    dlg.set_modal();
    cs.commit();
    eq.roundtrip(&mut st).unwrap();
    let _cb = attach_shm_and_commit(&shm, &cs, &qh, 200, 120);
    eq.roundtrip(&mut st).unwrap();

    let child_id = cs.id().protocol_id();
    assert_eq!(st.kbd_entered.last().copied(), Some(child_id));

    // Click exposed corner of parent P at (220, 220) -> modal redirect keeps focus on child C!
    let mut batch = Vec::new();
    push_ev(
        &mut batch,
        EV_ABS,
        ABS_X,
        ((220.0 / 1000.0) * ABS_MAX).round() as i32,
    );
    push_ev(
        &mut batch,
        EV_ABS,
        ABS_Y,
        ((220.0 / 800.0) * ABS_MAX).round() as i32,
    );
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut batch, EV_KEY, BTN_LEFT as u16, 1);
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut batch, EV_KEY, BTN_LEFT as u16, 0);
    push_ev(&mut batch, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(batch);
    eq.roundtrip(&mut st).unwrap();

    assert_eq!(st.kbd_entered.last().copied(), Some(child_id));
    server.stop();
}
