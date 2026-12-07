//! Milestone 3 Wayland integration tests: subsurface sync/desync & double-buffered placement,
//! `wp_fifo_v1`, `wp_tearing_control_v1`, `xdg_activation_v1`, `wp_color_management_v1`,
//! dual-tranche + multi-plane `zwp_linux_dmabuf_v1`, `wl_data_device` DnD,
//! `zwp_pointer_gestures_v1`, `zwp_idle_inhibit_manager_v1`, and real `wl_output` metrics.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_v1, wp_color_manager_v1, wp_image_description_creator_params_v1,
    wp_image_description_v1,
};
use wayland_protocols::wp::fifo::v1::client::{wp_fifo_manager_v1, wp_fifo_v1};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1, zwp_pointer_gesture_pinch_v1, zwp_pointer_gesture_swipe_v1,
    zwp_pointer_gestures_v1,
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1;
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1, wp_tearing_control_v1,
};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::bridge::{
    ADATASPACE_BT2020_PQ, ADATASPACE_DISPLAY_P3, ADATASPACE_SCRGB_LINEAR, ADATASPACE_SRGB,
    DisplayBackend, FrameResult, ROSETTA_COMPOSE_DEVICE, ROSETTA_COMPOSE_SOLID_COLOR,
    ROSETTA_LAYER_FLAG_ALLOW_TEARING,
};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{
    DRM_FORMAT_ABGR2101010, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12,
    DmabufFormatSet,
};
use crate::syncobj_registry::SyncobjRegistry;

use super::buffer::create_sealed_memfd;
use super::input_decode::{ABS_X, ABS_Y, BTN_MOUSE_MIN, EV_ABS, EV_KEY, EV_SYN, SYN_REPORT};
use super::tests::{MockBackend, MockEvents, push_ev, temp_socket_path, wait_until};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[derive(Default)]
struct M3Client {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    spb: Option<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    fifo_mgr: Option<wp_fifo_manager_v1::WpFifoManagerV1>,
    tearing_mgr: Option<wp_tearing_control_manager_v1::WpTearingControlManagerV1>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    color_mgr: Option<wp_color_manager_v1::WpColorManagerV1>,
    data_dev_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    gestures: Option<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,
    idle_inhibit: Option<zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1>,
    phys_mm: (i32, i32),
    refresh_mhz: i32,
    activation_token: Option<String>,
    activated_toplevels: Vec<bool>,
    color_done: bool,
    desc_ready_count: u32,
    tranche_flags: Vec<u32>,
    tranche_count: u32,
    feedback_done: bool,
    dnd_offer: Option<wl_data_offer::WlDataOffer>,
    dnd_entered: bool,
    dnd_motions: u32,
    dnd_dropped: bool,
    dnd_source_drop_performed: bool,
    dnd_source_finished: bool,
    dnd_source_target: Option<String>,
    dnd_chosen_action: u32,
}

impl Dispatch<wl_registry::WlRegistry, ()> for M3Client {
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
                "wl_subcompositor" => s.subcompositor = Some(reg.bind(name, 1, qh, ())),
                "wl_shm" => s.shm = Some(reg.bind(name, 1, qh, ())),
                "wp_single_pixel_buffer_manager_v1" => s.spb = Some(reg.bind(name, 1, qh, ())),
                "wl_output" => {
                    let _o: wl_output::WlOutput = reg.bind(name, version.min(4), qh, ());
                }
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_seat" => s.seat = Some(reg.bind(name, version.min(9), qh, ())),
                "zwp_linux_dmabuf_v1" => s.dmabuf = Some(reg.bind(name, version.min(4), qh, ())),
                "wp_fifo_manager_v1" => s.fifo_mgr = Some(reg.bind(name, 1, qh, ())),
                "wp_tearing_control_manager_v1" => {
                    s.tearing_mgr = Some(reg.bind(name, 1, qh, ()));
                }
                "xdg_activation_v1" => s.activation = Some(reg.bind(name, 1, qh, ())),
                "wp_color_manager_v1" => s.color_mgr = Some(reg.bind(name, 1, qh, ())),
                "wl_data_device_manager" => {
                    s.data_dev_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                }
                "zwp_pointer_gestures_v1" => {
                    s.gestures = Some(reg.bind(name, version.min(3), qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" => {
                    s.idle_inhibit = Some(reg.bind(name, 1, qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        ev: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_output::Event::Geometry {
                physical_width,
                physical_height,
                ..
            } => s.phys_mm = (physical_width, physical_height),
            wl_output::Event::Mode { refresh, .. } => s.refresh_mhz = refresh,
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for M3Client {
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        ev: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { states, .. } = ev {
            let activated = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&c| u32::from_ne_bytes(c))
                .any(|v| v == xdg_toplevel::State::Activated as u32);
            s.activated_toplevels.push(activated);
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        ev: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = ev {
            s.activation_token = Some(token);
        }
    }
}

impl Dispatch<wp_color_manager_v1::WpColorManagerV1, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wp_color_manager_v1::WpColorManagerV1,
        ev: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_color_manager_v1::Event::Done = ev {
            s.color_done = true;
        }
    }
}

impl Dispatch<wp_image_description_v1::WpImageDescriptionV1, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wp_image_description_v1::WpImageDescriptionV1,
        ev: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_image_description_v1::Event::Ready { .. } = ev {
            s.desc_ready_count += 1;
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        ev: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFlags { flags } => {
                if let Ok(f) = flags.into_result() {
                    s.tranche_flags.push(f.bits());
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone => s.tranche_count += 1,
            zwp_linux_dmabuf_feedback_v1::Event::Done => s.feedback_done = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wl_data_device::WlDataDevice,
        ev: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_data_device::Event::DataOffer { id } => s.dnd_offer = Some(id),
            wl_data_device::Event::Enter { serial, id, .. } => {
                s.dnd_entered = true;
                if let Some(offer) = id {
                    offer.accept(serial, Some("text/plain".into()));
                    offer.set_actions(
                        wl_data_device_manager::DndAction::Copy,
                        wl_data_device_manager::DndAction::Copy,
                    );
                    s.dnd_offer = Some(offer);
                }
            }
            wl_data_device::Event::Motion { .. } => s.dnd_motions += 1,
            wl_data_device::Event::Drop => s.dnd_dropped = true,
            _ => {}
        }
    }

    wayland_client::event_created_child!(M3Client, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        ev: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Action { dnd_action } = ev
            && let Ok(act) = dnd_action.into_result()
        {
            s.dnd_chosen_action = act.bits();
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wl_data_source::WlDataSource,
        ev: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_data_source::Event::Target { mime_type } => s.dnd_source_target = mime_type,
            wl_data_source::Event::DndDropPerformed => s.dnd_source_drop_performed = true,
            wl_data_source::Event::DndFinished => s.dnd_source_finished = true,
            _ => {}
        }
    }
}

macro_rules! noop_dispatch {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for M3Client {
                fn event(_: &mut Self, _: &$ty, _: <$ty as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
            }
        )*
    };
}

noop_dispatch!(
    wl_compositor::WlCompositor,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
    xdg_wm_base::XdgWmBase,
    wl_seat::WlSeat,
    wl_pointer::WlPointer,
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    wp_fifo_manager_v1::WpFifoManagerV1,
    wp_fifo_v1::WpFifoV1,
    wp_tearing_control_manager_v1::WpTearingControlManagerV1,
    wp_tearing_control_v1::WpTearingControlV1,
    xdg_activation_v1::XdgActivationV1,
    wp_color_management_surface_v1::WpColorManagementSurfaceV1,
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wl_data_device_manager::WlDataDeviceManager,
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
    zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1,
    zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
    zwp_pointer_gesture_hold_v1::ZwpPointerGestureHoldV1,
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
);

struct TestServerHarness {
    sock: std::path::PathBuf,
    server: WaylandServer,
    backend: Arc<MockBackend>,
    gpu_reg: Arc<GpuRegistry>,
    events: Arc<MockEvents>,
    frame_tx: Arc<dyn Fn(FrameResult) + Send + Sync>,
}

fn spawn_test_server(tag: &str, cfg: DisplayConfig) -> TestServerHarness {
    let sock = temp_socket_path(tag);
    let (senders, receivers) = WaylandServer::prepare_channels();
    let frame_tx = senders.frame_result_sender();
    let backend = Arc::new(MockBackend::new(Arc::clone(&frame_tx)));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let sync_reg = Arc::new(SyncobjRegistry::new());
    let events = Arc::new(MockEvents::default());
    let server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&gpu_reg),
        sync_reg,
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        cfg,
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);
    TestServerHarness {
        sock,
        server,
        backend,
        gpu_reg,
        events,
        frame_tx,
    }
}

#[test]
fn subsurface_sync_desync_and_pending_position_ordering() {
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
        ..
    } = spawn_test_server("subsurf", cfg);
    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<M3Client>();
    let qh = eq.handle();
    let mut cs = M3Client::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let subcomp = cs.subcompositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let spb = cs.spb.as_ref().unwrap().clone();

    let parent_surf = comp.create_surface(&qh, ());
    let xdg_s = wm.get_xdg_surface(&parent_surf, &qh, ());
    let _tl = xdg_s.get_toplevel(&qh, ());
    parent_surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let parent_buf = spb.create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &qh, ());
    parent_surf.attach(Some(&parent_buf), 0, 0);
    parent_surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    // Child subsurface defaults to synchronized: its commit and set_position must wait for parent commit.
    let child_surf = comp.create_surface(&qh, ());
    let child_sub = subcomp.get_subsurface(&child_surf, &parent_surf, &qh, ());
    child_sub.set_position(42, 24);
    let red_buf = spb.create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &qh, ());
    child_surf.attach(Some(&red_buf), 0, 0);
    child_surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    // Before parent commit, no red solid layer should appear in the scene.
    {
        let scenes = backend.scenes.lock().unwrap();
        let last = &scenes.last().unwrap().1;
        assert!(
            !last
                .iter()
                .any(|l| l.compose_mode == ROSETTA_COMPOSE_SOLID_COLOR && l.color_r == 255),
            "synchronized subsurface commit must not apply before parent commit"
        );
    }

    // Parent commit atomically applies both the child's cached commit AND pending position (42, 24).
    parent_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let scenes = backend.scenes.lock().unwrap();
        scenes.last().is_some_and(|(_, layers)| {
            layers.iter().any(|l| {
                l.compose_mode == ROSETTA_COMPOSE_SOLID_COLOR
                    && l.color_r == 255
                    && l.dst_left == 399 + 42
                    && l.dst_top == 299 + 24
            })
        })
    }));

    // Switch child to desync and commit green buffer: must apply immediately without parent commit.
    child_sub.set_desync();
    let green_buf = spb.create_u32_rgba_buffer(0, u32::MAX, 0, u32::MAX, &qh, ());
    child_surf.attach(Some(&green_buf), 0, 0);
    child_surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        let scenes = backend.scenes.lock().unwrap();
        scenes.last().is_some_and(|(_, layers)| {
            layers
                .iter()
                .any(|l| l.compose_mode == ROSETTA_COMPOSE_SOLID_COLOR && l.color_g == 255)
        })
    }));

    server.stop();
}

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

    // Seed two 10-bit HDR dmabuf handles and verify dataspace + tearing flag + FIFO barrier.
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

    // Deliver FrameResult::Submitted -> barrier clears -> commit #2 submits with ADATASPACE_DISPLAY_P3,
    // cleared HDR metadata, and exact partial buffer damage rect.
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

    // 5. Verify full wl_data_device DnD lifecycle: start_drag -> enter -> motion -> drop -> finish.
    let ddm = cs.data_dev_mgr.as_ref().unwrap().clone();
    let dev = ddm.get_data_device(&seat, &qh, ());
    let src = ddm.create_data_source(&qh, ());
    src.offer("text/plain".into());
    src.set_actions(wl_data_device_manager::DndAction::Copy);
    // Position pointer over centered 640x480 window (origin 80, 60 -> center 400, 300).
    let mut move_ev = Vec::new();
    push_ev(&mut move_ev, EV_ABS, ABS_X, 32768);
    push_ev(&mut move_ev, EV_ABS, ABS_Y, 32768);
    push_ev(&mut move_ev, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(move_ev);
    eq.roundtrip(&mut cs).unwrap();

    dev.start_drag(Some(&src), &surf, None, 1);
    eq.roundtrip(&mut cs).unwrap();
    eq.roundtrip(&mut cs).unwrap();
    assert!(cs.dnd_entered);
    assert_eq!(cs.dnd_source_target.as_deref(), Some("text/plain"));
    assert_eq!(
        cs.dnd_chosen_action,
        wl_data_device_manager::DndAction::Copy.bits()
    );

    // Move pointer slightly during drag -> wl_data_device.motion; release button -> drop.
    let mut drag_ev = Vec::new();
    push_ev(&mut drag_ev, EV_ABS, ABS_X, 33000);
    push_ev(&mut drag_ev, EV_ABS, ABS_Y, 33000);
    push_ev(&mut drag_ev, EV_SYN, SYN_REPORT, 0);
    push_ev(&mut drag_ev, EV_KEY, BTN_MOUSE_MIN, 0);
    push_ev(&mut drag_ev, EV_SYN, SYN_REPORT, 0);
    server.send_input_events(drag_ev);
    assert!(wait_until(Duration::from_secs(2), || {
        let _ = eq.roundtrip(&mut cs);
        cs.dnd_dropped && cs.dnd_source_drop_performed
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
