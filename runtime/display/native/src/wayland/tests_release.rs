//! Host-side Wayland tests for Tier 1 async `ASurfaceControl` 3D buffer release lifecycle:
//! discarded pending frames must immediately free superseded buffers that are no longer
//! referenced, while never prematurely releasing buffers still displayed or in flight.

use std::collections::{HashMap, HashSet};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_buffer, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::bridge::{DisplayBackend, FrameResult};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DRM_FORMAT_ABGR8888, DmabufFormatSet};
use crate::syncobj_registry::SyncobjRegistry;

use super::shm::create_sealed_memfd;
use super::tests::{MockBackend, MockEvents, temp_socket_path};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[derive(Default)]
struct ReleaseClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    released: HashSet<u32>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ReleaseClient {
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
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "zwp_linux_dmabuf_v1" => s.dmabuf = Some(reg.bind(name, version.min(4), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ReleaseClient {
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

impl Dispatch<wl_buffer::WlBuffer, u32> for ReleaseClient {
    fn event(
        s: &mut Self,
        _: &wl_buffer::WlBuffer,
        ev: wl_buffer::Event,
        cb: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            s.released.insert(*cb);
        }
    }
}

macro_rules! noop_dispatch {
    ($($t:ty),+ $(,)?) => {
        $(
            impl Dispatch<$t, ()> for ReleaseClient {
                fn event(
                    _: &mut Self,
                    _: &$t,
                    _: <$t as wayland_client::Proxy>::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {}
            }
        )+
    };
}

noop_dispatch!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    xdg_wm_base::XdgWmBase,
    xdg_toplevel::XdgToplevel,
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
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

fn make_dmabuf(
    dmabuf: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    backend: &MockBackend,
    gpu_reg: &GpuRegistry,
    qh: &QueueHandle<ReleaseClient>,
    cb: u32,
) -> (std::os::fd::OwnedFd, wl_buffer::WlBuffer) {
    let fd = create_sealed_memfd(&format!("rel-{cb}"), &[0u8; 4096]).unwrap();
    backend.seed_cb(cb);
    gpu_reg.register_fd(fd.as_fd(), cb).unwrap();
    let params = dmabuf.create_params(qh, ());
    params.add(fd.as_fd(), 0, 0, 800 * 4, 0, 0);
    let buf = params.create_immed(
        800,
        600,
        DRM_FORMAT_ABGR8888,
        zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
        cb,
    );
    (fd, buf)
}

#[test]
fn discarded_pending_3d_frame_releases_only_unreferenced_buffers_immediately() {
    let sock = temp_socket_path("tier1_rel");
    let (senders, receivers) = WaylandServer::prepare_channels();
    let frame_tx = senders.frame_result_sender();
    let backend = Arc::new(MockBackend::new(Arc::clone(&frame_tx)));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let events = Arc::new(MockEvents::default());
    let mut server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&gpu_reg),
        Arc::new(SyncobjRegistry::new()),
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        DisplayConfig::default(),
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);

    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<ReleaseClient>();
    let qh = eq.handle();
    let mut cs = ReleaseClient::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let dmabuf = cs.dmabuf.as_ref().unwrap().clone();

    let surf = comp.create_surface(&qh, ());
    let xdg_s = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg_s.get_toplevel(&qh, ());
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();

    let (_f0, b0) = make_dmabuf(&dmabuf, &backend, &gpu_reg, &qh, 900);
    let (_f1, b1) = make_dmabuf(&dmabuf, &backend, &gpu_reg, &qh, 901);
    let (_f2, b2) = make_dmabuf(&dmabuf, &backend, &gpu_reg, &qh, 902);
    let (_f3, b3) = make_dmabuf(&dmabuf, &backend, &gpu_reg, &qh, 903);

    // 1. Present B0 (auto_present = true): B0 is now actively displayed on HWC.
    surf.attach(Some(&b0), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend
            .scenes
            .lock()
            .unwrap()
            .last()
            .is_some_and(|(_, ls)| ls.iter().any(|l| l.cb_handle == 900))
    }));

    // 2. Switch to Tier 1 async mode: commit B1 -> Submitted (in-flight in SurfaceFlinger, not Presented yet).
    backend.auto_present.store(false, Ordering::SeqCst);
    let len_before_b1 = backend.scenes.lock().unwrap().len();
    surf.attach(Some(&b1), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend.scenes.lock().unwrap().len() > len_before_b1
    }));
    let seq_b1 = backend.scenes.lock().unwrap().last().unwrap().0;
    frame_tx(FrameResult::Submitted { seq: seq_b1 });
    eq.roundtrip(&mut cs).unwrap();
    assert!(
        !cs.released.contains(&900),
        "B0 must remain pinned while displayed"
    );

    // 3. Fast immediate client commits B2 (pending VSYNC), then commits B3 superseding B2.
    let len_before_b2 = backend.scenes.lock().unwrap().len();
    surf.attach(Some(&b2), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend.scenes.lock().unwrap().len() > len_before_b2
    }));
    let seq_b2 = backend.scenes.lock().unwrap().last().unwrap().0;

    let len_before_b3 = backend.scenes.lock().unwrap().len();
    surf.attach(Some(&b3), 0, 0);
    surf.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(wait_for(Duration::from_secs(1), || {
        backend.scenes.lock().unwrap().len() > len_before_b3
    }));
    let seq_b3 = backend.scenes.lock().unwrap().last().unwrap().0;

    // VsyncPresenter discards seq_b2 as soon as seq_b3 replaces it in shared.pending.
    frame_tx(FrameResult::Discarded { seq: seq_b2 });

    // B2 MUST release immediately (never trapped on seq_b3's future OnComplete!), while B0
    // (displayed) and B1 (in-flight in SurfaceFlinger) MUST NOT release prematurely.
    assert!(
        wait_for(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.released.contains(&902)
        }),
        "discarded pending buffer B2 must be released immediately without waiting for B3 OnComplete"
    );
    assert!(
        !cs.released.contains(&900),
        "displayed buffer B0 must not release before B1 presents"
    );
    assert!(
        !cs.released.contains(&901),
        "in-flight SurfaceFlinger buffer B1 must not release prematurely on unrelated discard"
    );

    // 4. Now B1's ASurfaceTransaction_OnComplete fires: B0 must release, B1 stays displayed.
    frame_tx(FrameResult::Presented {
        seq: seq_b1,
        vsync_time_ns: 10_000,
        release_fences: HashMap::new(),
    });
    assert!(
        wait_for(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.released.contains(&900)
        }),
        "B0 must release once B1 presents"
    );
    assert!(
        !cs.released.contains(&901),
        "B1 must remain pinned as the newly displayed buffer until B3 presents"
    );

    // 5. Finally B3 presents: B1 must now release.
    frame_tx(FrameResult::Presented {
        seq: seq_b3,
        vsync_time_ns: 20_000,
        release_fences: HashMap::new(),
    });
    assert!(
        wait_for(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.released.contains(&901)
        }),
        "B1 must release once B3 presents"
    );

    server.stop();
    let _ = std::fs::remove_file(&sock);
}

#[test]
fn shared_dmabuf_refcount_multi_buffer_and_two_surface_release_safety() {
    let sock = temp_socket_path("shared_cb_rel");
    let (senders, receivers) = WaylandServer::prepare_channels();
    let frame_tx = senders.frame_result_sender();
    let backend = Arc::new(MockBackend::new(Arc::clone(&frame_tx)));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let mut server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&gpu_reg),
        Arc::new(SyncobjRegistry::new()),
        Arc::new(MockEvents::default()) as Arc<dyn WaylandEvents>,
        DisplayConfig::default(),
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);

    let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
    let mut eq = conn.new_event_queue::<ReleaseClient>();
    let qh = eq.handle();
    let mut cs = ReleaseClient::default();
    conn.display().get_registry(&qh, ());
    eq.roundtrip(&mut cs).unwrap();

    let comp = cs.compositor.as_ref().unwrap().clone();
    let wm = cs.wm_base.as_ref().unwrap().clone();
    let dmabuf = cs.dmabuf.as_ref().unwrap().clone();

    // Two wl_buffers referencing the same ColorBuffer 950 (refcount = 1 seed + 2 imports = 3).
    let shared_fd = create_sealed_memfd("shared-950", &[0u8; 4096]).unwrap();
    backend.seed_cb(950);
    gpu_reg.register_fd(shared_fd.as_fd(), 950).unwrap();
    let p_a = dmabuf.create_params(&qh, ());
    p_a.add(shared_fd.as_fd(), 0, 0, 400 * 4, 0, 0);
    let buf_a = p_a.create_immed(
        400,
        300,
        DRM_FORMAT_ABGR8888,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        950,
    );
    let p_b = dmabuf.create_params(&qh, ());
    p_b.add(shared_fd.as_fd(), 0, 0, 400 * 4, 0, 0);
    let buf_b = p_b.create_immed(
        400,
        300,
        DRM_FORMAT_ABGR8888,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        9500,
    );
    let (_f_other, buf_other) = make_dmabuf(&dmabuf, &backend, &gpu_reg, &qh, 951);
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(backend.ref_count(950), 3);

    // Map two toplevels both presenting CB 950.
    let s1 = comp.create_surface(&qh, ());
    let x1 = wm.get_xdg_surface(&s1, &qh, ());
    let _t1 = x1.get_toplevel(&qh, ());
    s1.commit();
    let s2 = comp.create_surface(&qh, ());
    let x2 = wm.get_xdg_surface(&s2, &qh, ());
    let _t2 = x2.get_toplevel(&qh, ());
    s2.commit();
    eq.roundtrip(&mut cs).unwrap();

    s1.attach(Some(&buf_a), 0, 0);
    s1.commit();
    s2.attach(Some(&buf_b), 0, 0);
    s2.commit();
    eq.roundtrip(&mut cs).unwrap();

    // Switch s1 to CB 951 while s2 still displays CB 950: buf_a MUST NOT release yet because
    // CB 950 is still scanned out on s2 (and no hardware release fence was returned for CB 950).
    s1.attach(Some(&buf_other), 0, 0);
    s1.commit();
    eq.roundtrip(&mut cs).unwrap();
    assert!(
        !cs.released.contains(&950),
        "CB 950 must stay pinned while s2 still displays it"
    );

    // Destroying buf_a while buf_b still holds CB 950 drops its refcount immediately (3 -> 2).
    buf_a.destroy();
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(backend.ref_count(950), 2);

    // Once s2 unmaps CB 950, server.stop() must release all remaining active dmabuf refcounts.
    let p_c = dmabuf.create_params(&qh, ());
    p_c.add(shared_fd.as_fd(), 0, 0, 400 * 4, 0, 0);
    let _buf_c = p_c.create_immed(
        400,
        300,
        DRM_FORMAT_ABGR8888,
        zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        9501,
    );
    eq.roundtrip(&mut cs).unwrap();
    assert_eq!(backend.ref_count(950), 3);

    // Stop server while two live wl_buffers still reference CB 950: shutdown_cleanup must close both.
    server.stop();
    assert_eq!(
        backend.ref_count(950),
        1,
        "shutdown_cleanup must close every active wl_buffer refcount for the same cb_handle"
    );
    let _ = std::fs::remove_file(&sock);
}
