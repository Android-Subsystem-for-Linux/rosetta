//! `wp_linux_drm_syncobj_v1` integration tests: out-of-order acquire/release timeline fences and
//! atomic `SyncobjBlocker` + synchronized `wl_subsurface` commit coordination.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use wayland_client::Connection;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1;

use crate::bridge::{DisplayBackend, ROSETTA_COMPOSE_SOLID_COLOR};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DRM_FORMAT_ABGR8888, DmabufFormatSet};
use crate::syncobj_registry::SyncobjRegistry;

use super::shm::create_sealed_memfd;
use super::tests::{ClientState, MockBackend, MockEvents, temp_socket_path, wait_until};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

#[test]
fn wp_linux_drm_syncobj_v1_out_of_order_acquire_and_release() {
    let sock = temp_socket_path("syncobj");
    let (senders, receivers) = WaylandServer::prepare_channels();
    let backend = Arc::new(MockBackend::new(senders.frame_result_sender()));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let sync_reg = Arc::new(SyncobjRegistry::new());
    let events = Arc::new(MockEvents::default());
    let cfg = DisplayConfig {
        width: 800,
        height: 600,
        refresh_mhz: 60_000,
        scale: 1.0,
        phys_width_mm: 70,
        phys_height_mm: 150,
    };
    let mut server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&gpu_reg),
        Arc::clone(&sync_reg),
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        cfg,
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);

    let (acq_id, acq_carrier, _acq_notify) = sync_reg.create(false).expect("create acq");
    let (rel_id, rel_carrier, _rel_notify) = sync_reg.create(false).expect("create rel");
    let acq_tl_host = sync_reg.lookup_id(acq_id).expect("acq timeline");
    let rel_tl_host = sync_reg.lookup_id(rel_id).expect("rel timeline");

    let dma_fd1 = create_sealed_memfd("syncobj-dma-1", &[0u8; 4096]).expect("dma1");
    let dma_fd2 = create_sealed_memfd("syncobj-dma-2", &[0u8; 4096]).expect("dma2");
    backend.seed_cb(901);
    backend.seed_cb(902);
    gpu_reg.register_fd(dma_fd1.as_fd(), 901).expect("reg 901");
    gpu_reg.register_fd(dma_fd2.as_fd(), 902).expect("reg 902");

    {
        let stream = UnixStream::connect(&sock).expect("connect");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut eq = conn.new_event_queue::<ClientState>();
        let qh = eq.handle();
        let mut cs = ClientState::default();
        conn.display().get_registry(&qh, ());
        eq.roundtrip(&mut cs).expect("roundtrip 1");
        assert!(!cs.saw_deprecated_explicit_sync);

        let comp = cs.compositor.clone().expect("wl_compositor");
        let wm_base = cs.wm_base.clone().expect("xdg_wm_base");
        let dmabuf = cs.dmabuf.clone().expect("dmabuf");
        let sync_mgr = cs
            .syncobj_mgr
            .clone()
            .expect("wp_linux_drm_syncobj_manager_v1");

        let surf = comp.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
        let _top = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        eq.roundtrip(&mut cs).expect("configure");

        let p1 = dmabuf.create_params(&qh, ());
        p1.add(dma_fd1.as_fd(), 0, 0, 800 * 4, 0, 0);
        let buf1 = p1.create_immed(
            800,
            600,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        let p2 = dmabuf.create_params(&qh, ());
        p2.add(dma_fd2.as_fd(), 0, 0, 800 * 4, 0, 0);
        let buf2 = p2.create_immed(
            800,
            600,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );

        let acq_tl = sync_mgr.import_timeline(acq_carrier.as_fd(), &qh, ());
        let rel_tl = sync_mgr.import_timeline(rel_carrier.as_fd(), &qh, ());
        let sync_surf = sync_mgr.get_surface(&surf, &qh, ());

        let has_cb = |cb: u32| {
            backend
                .scenes
                .lock()
                .unwrap()
                .iter()
                .any(|(_, layers)| layers.iter().any(|l| l.cb_handle == cb))
        };

        // Commit frame 1 BEFORE acquire point 1 has even materialized (out-of-order submit).
        surf.attach(Some(&buf1), 0, 0);
        sync_surf.set_acquire_point(&acq_tl, 0, 1);
        sync_surf.set_release_point(&rel_tl, 0, 1);
        surf.commit();
        eq.roundtrip(&mut cs).expect("commit frame 1");
        assert!(
            !has_cb(901),
            "frame 1 must wait for acquire point 1 materialization"
        );

        // Materialize acquire point 1 with an unsignaled pipe fence: frame must still wait.
        let (fence_r, fence_w) = rustix::pipe::pipe().expect("pipe");
        acq_tl_host.signal_point(1, Some(fence_r));
        std::thread::sleep(Duration::from_millis(20));
        assert!(
            !has_cb(901),
            "frame 1 must wait for in-flight acquire fence readiness"
        );

        // Signal the fence -> frame 1 presents!
        let _ = rustix::io::write(&fence_w, &[1u8]);
        assert!(wait_until(Duration::from_secs(1), || has_cb(901)));
        assert_eq!(acq_tl_host.signaled_point(), 1);
        assert_eq!(
            rel_tl_host.signaled_point(),
            0,
            "frame 1 release point must stay unsignaled while displayed"
        );

        // Commit frame 2 with already-signaled acquire point 2 and an unsignaled hardware release
        // fence attached to frame 1 (cb=901): frame 1's release timeline point 1 must materialize
        // with that exact hardware release fence FD until the fence signals!
        let (rel_fence_r, rel_fence_w) = rustix::pipe::pipe().expect("release fence pipe");
        backend.set_next_release_fence(901, rel_fence_r);
        acq_tl_host.signal_point(2, None);
        surf.attach(Some(&buf2), 0, 0);
        sync_surf.set_acquire_point(&acq_tl, 0, 2);
        sync_surf.set_release_point(&rel_tl, 0, 2);
        surf.commit();
        eq.roundtrip(&mut cs).expect("commit frame 2");
        assert!(wait_until(Duration::from_secs(1), || {
            has_cb(902) && matches!(rel_tl_host.export_point_fd(1), Ok(Some(_)))
        }));
        let exported_rel = rel_tl_host
            .export_point_fd(1)
            .expect("point 1 materialized")
            .expect("point 1 carries hardware release fence fd");
        assert_eq!(
            rel_tl_host.signaled_point(),
            0,
            "release point 1 must remain unsignaled until hardware release fence signals"
        );
        let _ = rustix::io::write(&rel_fence_w, &[1u8]);
        drop(exported_rel);
        assert!(
            wait_until(Duration::from_secs(1), || rel_tl_host.signaled_point() == 1),
            "calloop must automatically advance release timeline signaled_point when hardware fence signals"
        );

        sync_surf.destroy();
        acq_tl.destroy();
        rel_tl.destroy();
        buf1.destroy();
        buf2.destroy();
        eq.roundtrip(&mut cs).expect("cleanup");
    }

    sync_reg.remove(acq_id);
    sync_reg.remove(rel_id);
    server.stop();
}

#[test]
fn syncobj_blocker_with_synchronized_subsurface_commits_atomically() {
    let sock = temp_socket_path("syncobj-subsurf");
    let (senders, receivers) = WaylandServer::prepare_channels();
    let backend = Arc::new(MockBackend::new(senders.frame_result_sender()));
    let gpu_reg = Arc::new(GpuRegistry::new());
    let sync_reg = Arc::new(SyncobjRegistry::new());
    let events = Arc::new(MockEvents::default());
    let cfg = DisplayConfig {
        width: 800,
        height: 600,
        refresh_mhz: 60_000,
        scale: 1.0,
        phys_width_mm: 70,
        phys_height_mm: 150,
    };
    let mut server = WaylandServer::start_with_channels(
        sock.clone(),
        Arc::clone(&backend) as Arc<dyn DisplayBackend>,
        Arc::clone(&gpu_reg),
        Arc::clone(&sync_reg),
        Arc::clone(&events) as Arc<dyn WaylandEvents>,
        cfg,
        DmabufFormatSet::default(),
        super::TitlebarFontConfig::default(),
        senders,
        receivers,
    )
    .expect("start WaylandServer");
    server.set_visibility(true);

    let (acq_id, acq_carrier, _) = sync_reg.create(false).expect("create acq");
    let (rel_id, rel_carrier, _) = sync_reg.create(false).expect("create rel");
    let acq_tl_host = sync_reg.lookup_id(acq_id).expect("acq timeline");

    let dma_fd = create_sealed_memfd("syncobj-sub-dma", &[0u8; 4096]).expect("dma");
    backend.seed_cb(905);
    gpu_reg.register_fd(dma_fd.as_fd(), 905).expect("reg 905");

    {
        let conn = Connection::from_socket(UnixStream::connect(&sock).unwrap()).unwrap();
        let mut eq = conn.new_event_queue::<ClientState>();
        let qh = eq.handle();
        let mut cs = ClientState::default();
        conn.display().get_registry(&qh, ());
        eq.roundtrip(&mut cs).unwrap();

        let comp = cs.compositor.clone().unwrap();
        let subcomp = cs.subcompositor.clone().unwrap();
        let spb = cs.spb.clone().unwrap();
        let wm_base = cs.wm_base.clone().unwrap();
        let dmabuf = cs.dmabuf.clone().unwrap();
        let sync_mgr = cs.syncobj_mgr.clone().unwrap();

        // Map parent toplevel with initial solid blue buffer so the window is already placed.
        let parent = comp.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&parent, &qh, ());
        let _top = xdg.get_toplevel(&qh, ());
        parent.commit();
        eq.roundtrip(&mut cs).unwrap();

        let blue = spb.create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &qh, ());
        parent.attach(Some(&blue), 0, 0);
        parent.commit();
        eq.roundtrip(&mut cs).unwrap();

        // Attach a synchronized child subsurface with a red single-pixel buffer at (+20, +15).
        let child = comp.create_surface(&qh, ());
        let child_sub = subcomp.get_subsurface(&child, &parent, &qh, ());
        child_sub.set_position(20, 15);
        let red = spb.create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &qh, ());
        child.attach(Some(&red), 0, 0);
        child.commit();

        // Parent commits a dmabuf gated on an unmaterialized syncobj acquire point.
        let p = dmabuf.create_params(&qh, ());
        p.add(dma_fd.as_fd(), 0, 0, 400 * 4, 0, 0);
        let buf = p.create_immed(
            400,
            300,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        let acq_tl = sync_mgr.import_timeline(acq_carrier.as_fd(), &qh, ());
        let rel_tl = sync_mgr.import_timeline(rel_carrier.as_fd(), &qh, ());
        let sync_surf = sync_mgr.get_surface(&parent, &qh, ());
        parent.attach(Some(&buf), 0, 0);
        sync_surf.set_acquire_point(&acq_tl, 0, 1);
        sync_surf.set_release_point(&rel_tl, 0, 1);
        parent.commit();
        eq.roundtrip(&mut cs).unwrap();

        // While parent's SyncobjBlocker is pending, NEITHER parent cb=905 NOR red child may appear.
        std::thread::sleep(Duration::from_millis(25));
        {
            let scenes = backend.scenes.lock().unwrap();
            let last = &scenes.last().unwrap().1;
            assert!(
                !last.iter().any(|l| l.cb_handle == 905),
                "parent dmabuf must stay gated on SyncobjBlocker"
            );
            assert!(
                !last
                    .iter()
                    .any(|l| l.compose_mode == ROSETTA_COMPOSE_SOLID_COLOR && l.color_r == 255),
                "synchronized child subsurface must stay gated behind parent SyncobjBlocker"
            );
        }

        // Materialize & signal acquire point -> parent dmabuf AND synchronized red child appear atomically.
        let (fence_r, fence_w) = rustix::pipe::pipe().expect("pipe");
        acq_tl_host.signal_point(1, Some(fence_r));
        let _ = rustix::io::write(&fence_w, &[1u8]);
        assert!(wait_until(Duration::from_secs(2), || {
            let scenes = backend.scenes.lock().unwrap();
            scenes.last().is_some_and(|(_, layers)| {
                let parent_layer = layers.iter().find(|l| l.cb_handle == 905);
                let child_layer = layers
                    .iter()
                    .find(|l| l.compose_mode == ROSETTA_COMPOSE_SOLID_COLOR && l.color_r == 255);
                match (parent_layer, child_layer) {
                    (Some(pl), Some(cl)) => {
                        cl.dst_left == pl.dst_left + 20 && cl.dst_top == pl.dst_top + 15
                    }
                    _ => false,
                }
            })
        }));

        sync_surf.destroy();
        acq_tl.destroy();
        rel_tl.destroy();
        buf.destroy();
        eq.roundtrip(&mut cs).unwrap();
    }

    sync_reg.remove(acq_id);
    sync_reg.remove(rel_id);
    server.stop();
}
