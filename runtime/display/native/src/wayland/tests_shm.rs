//! Host-side Wayland integration tests verifying double-buffered 2D `wl_shm` ping-pong slot
//! flipping, lossless partial-damage union across flips, and dual-slot deferred cleanup.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::bridge::{DisplayBackend, FrameResult};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DmabufFormatSet, PixelRect};
use crate::syncobj_registry::SyncobjRegistry;

use super::buffer::create_sealed_memfd;
use super::tests::{MockBackend, MockEvents, temp_socket_path};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[derive(Default)]
struct ShmTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ShmTestClient {
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(reg.bind(name, 6, qh, ())),
                "wl_shm" => s.shm = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, 6, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ShmTestClient {
    fn event(
        _: &mut Self,
        surf: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surf.ack_configure(serial);
        }
    }
}

macro_rules! noop_dispatch {
    ($($t:ty),+ $(,)?) => {
        $(
            impl Dispatch<$t, ()> for ShmTestClient {
                fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
            }
        )+
    };
}

noop_dispatch!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    xdg_wm_base::XdgWmBase,
    xdg_toplevel::XdgToplevel,
);

fn wait_for(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

#[test]
fn shm_double_buffering_ping_pongs_slots_unions_damage_and_cleans_up_both() {
    let sock = temp_socket_path("shm_dblbuf");
    let (senders, receivers) = WaylandServer::prepare_channels();
    let frame_tx = senders.frame_result_sender();
    let backend = Arc::new(MockBackend::new(Arc::clone(&frame_tx)));
    let events = Arc::new(MockEvents::default());
    let mut server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::new(GpuRegistry::new()),
        Arc::new(SyncobjRegistry::new()),
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        DisplayConfig::default(),
        DmabufFormatSet::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);

    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<ShmTestClient>();
    let qh = eq.handle();
    let mut cs = ShmTestClient::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let shm = cs.shm.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();

    let surf = comp.create_surface(&qh, ());
    let xdg_s = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg_s.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let pixels = vec![0x44u8; 200 * 100 * 4];
    let fd = create_sealed_memfd("shm-dblbuf", &pixels).unwrap();
    let pool = shm.create_pool(fd.as_fd(), pixels.len() as i32, &qh, ());
    let buf = pool.create_buffer(0, 200, 100, 200 * 4, wl_shm::Format::Argb8888, &qh, ());

    // Commit 1: initializes slot0 with full 200x100 upload and presents it.
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend.uploads.lock().unwrap().len() == 1 && !backend.scenes.lock().unwrap().is_empty()
    }));
    let (slot0, rect0) = backend.uploads.lock().unwrap()[0];
    assert_eq!(
        rect0,
        PixelRect {
            x: 0,
            y: 0,
            width: 200,
            height: 100
        }
    );

    // Commit 2 with partial damage D1=(10,10 20x20): slot0 is currently displayed, so compositor
    // must ping-pong to slot1 and upload the full frame (first initialization of slot1).
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(10, 10, 20, 20);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend.uploads.lock().unwrap().len() == 2
    }));
    let (slot1, rect1) = backend.uploads.lock().unwrap()[1];
    assert_ne!(slot1, slot0, "must ping-pong to distinct back slot");
    assert_eq!(
        rect1,
        PixelRect {
            x: 0,
            y: 0,
            width: 200,
            height: 100
        }
    );

    // Commit 3 with partial damage D2=(100,40 30x20): slot1 is displayed, so compositor flips
    // back to slot0 and uploads union(D1, D2) = (10,10 120x50).
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(100, 40, 30, 20);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend.uploads.lock().unwrap().len() == 3
    }));
    let (slot2, rect2) = backend.uploads.lock().unwrap()[2];
    assert_eq!(slot2, slot0, "must flip back to slot0");
    assert_eq!(
        rect2,
        PixelRect {
            x: 10,
            y: 10,
            width: 120,
            height: 50
        }
    );

    // Pause presentation: commit 4 flips to slot1 (busy slot0 stays untouched), then commit 5
    // while slot1 is NOT yet presented must update slot1 in place instead of clobbering slot0.
    backend
        .auto_present
        .store(false, std::sync::atomic::Ordering::SeqCst);
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(0, 0, 10, 10);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let (slot3, _) = backend.uploads.lock().unwrap()[3];
    assert_eq!(slot3, slot1);

    // Ensure slot1 enters in-flight, then emit FrameResult::Discarded or leave hidden? Instead
    // mark invisible so slot1 is no longer busy on display and verify in-place reuse!
    server.set_visibility(false);
    // Let pending scene complete cleanly so neither slot is busy.
    if let Some(last_seq) = backend.scenes.lock().unwrap().last().map(|(seq, _)| *seq) {
        (frame_tx)(FrameResult::Discarded { seq: last_seq });
    }
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(5, 5, 10, 10);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    let (slot4, rect4) = backend.uploads.lock().unwrap()[4];
    assert_eq!(slot4, slot1, "non-busy front slot must be updated in place");
    assert_eq!(
        rect4,
        PixelRect {
            x: 5,
            y: 5,
            width: 10,
            height: 10
        }
    );

    // Destroy surface and disconnect: BOTH staging slots must be closed cleanly (refcount == 0).
    surf.destroy();
    eq.roundtrip(&mut cs).unwrap();
    drop(conn);
    assert!(wait_for(Duration::from_secs(1), || {
        backend.ref_count(slot0) == 0 && backend.ref_count(slot1) == 0
    }));

    server.stop();
    let _ = std::fs::remove_file(&sock);
}
