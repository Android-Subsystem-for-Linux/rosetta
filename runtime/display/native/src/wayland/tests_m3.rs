//! Shared M3 test client & server harness plus subsurface sync/desync integration test.
//! FIFO/tearing/color/activation live in `tests_m3_fifo.rs`; dmabuf/DnD/gestures/idle/pointer-lock
//! live in `tests_m3_ext.rs`.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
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
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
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

use crate::bridge::{DisplayBackend, FrameResult, ROSETTA_COMPOSE_SOLID_COLOR};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::DmabufFormatSet;
use crate::syncobj_registry::SyncobjRegistry;

use super::tests::{MockBackend, MockEvents, temp_socket_path, wait_until};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[derive(Default)]
pub(super) struct M3Client {
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    pub(super) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub(super) shm: Option<wl_shm::WlShm>,
    pub(super) spb: Option<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
    pub(super) wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pub(super) dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    pub(super) fifo_mgr: Option<wp_fifo_manager_v1::WpFifoManagerV1>,
    pub(super) tearing_mgr: Option<wp_tearing_control_manager_v1::WpTearingControlManagerV1>,
    pub(super) activation: Option<xdg_activation_v1::XdgActivationV1>,
    pub(super) color_mgr: Option<wp_color_manager_v1::WpColorManagerV1>,
    pub(super) data_dev_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub(super) gestures: Option<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,
    pub(super) idle_inhibit: Option<zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1>,
    pub(super) pointer_constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    pub(super) phys_mm: (i32, i32),
    pub(super) refresh_mhz: i32,
    pub(super) activation_token: Option<String>,
    pub(super) activated_toplevels: Vec<bool>,
    pub(super) color_done: bool,
    pub(super) desc_ready_count: u32,
    pub(super) tranche_flags: Vec<u32>,
    pub(super) tranche_count: u32,
    pub(super) feedback_done: bool,
    pub(super) last_button_serial: u32,
    pub(super) pointer_enters: u32,
    pub(super) pointer_motions: Vec<(f64, f64)>,
    pub(super) pointer_locked_events: u32,
    pub(super) pointer_unlocked_events: u32,
    pub(super) pointer_confined_events: u32,
    pub(super) dnd_offer: Option<wl_data_offer::WlDataOffer>,
    pub(super) dnd_entered: bool,
    pub(super) dnd_motions: u32,
    pub(super) dnd_dropped: bool,
    pub(super) dnd_source_drop_performed: bool,
    pub(super) dnd_source_finished: bool,
    pub(super) dnd_source_target: Option<String>,
    pub(super) dnd_chosen_action: u32,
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
                "zwp_pointer_constraints_v1" => {
                    s.pointer_constraints = Some(reg.bind(name, 1, qh, ()));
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

impl Dispatch<wl_pointer::WlPointer, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_pointer::Event::Enter { .. } => s.pointer_enters += 1,
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => s.pointer_motions.push((surface_x, surface_y)),
            wl_pointer::Event::Button { serial, .. } => s.last_button_serial = serial,
            _ => {}
        }
    }
}

impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        ev: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_locked_pointer_v1::Event::Locked => s.pointer_locked_events += 1,
            zwp_locked_pointer_v1::Event::Unlocked => s.pointer_unlocked_events += 1,
            _ => {}
        }
    }
}

impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for M3Client {
    fn event(
        s: &mut Self,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        ev: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_confined_pointer_v1::Event::Confined = ev {
            s.pointer_confined_events += 1;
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
    zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
);

pub(super) struct TestServerHarness {
    pub(super) sock: std::path::PathBuf,
    pub(super) server: WaylandServer,
    pub(super) backend: Arc<MockBackend>,
    pub(super) gpu_reg: Arc<GpuRegistry>,
    pub(super) events: Arc<MockEvents>,
    pub(super) frame_tx: Arc<dyn Fn(FrameResult) + Send + Sync>,
}

pub(super) fn spawn_test_server(tag: &str, cfg: DisplayConfig) -> TestServerHarness {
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
