//! Host-side Wayland protocol integration tests exercising `WaylandServer` with a real
//! `wayland-client` over a Unix socket (runs on macOS and Linux via `bazel test //runtime/display:host_test`).

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1,
    wp_linux_drm_syncobj_timeline_v1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::bridge::{
    DisplayBackend, FrameResult, ROSETTA_LAYER_FLAG_DIRECT_SCANOUT, RosettaComposeLayer, ShmSource,
    ShmUploadError,
};
use crate::gpu_registry::GpuRegistry;
use crate::pixel::{DRM_FORMAT_ABGR8888, DmabufFormatSet, PixelRect};
use crate::syncobj_registry::SyncobjRegistry;

use super::buffer::create_sealed_memfd;
use super::input_decode::{EV_KEY, EV_SYN, KEY_F4, SYN_REPORT};
use super::{DisplayConfig, WaylandEvents, WaylandServer};

pub(super) struct MockBackend {
    next_cb: AtomicU32,
    refs: Mutex<HashMap<u32, i32>>,
    pub(super) scenes: Mutex<Vec<(u64, Vec<RosettaComposeLayer>)>>,
    pub(super) uploads: Mutex<Vec<(u32, PixelRect)>>,
    next_release_fences: Mutex<HashMap<u32, std::os::fd::OwnedFd>>,
    pub(super) auto_present: AtomicBool,
    on_frame: Arc<dyn Fn(FrameResult) + Send + Sync>,
}

impl MockBackend {
    pub(super) fn new(on_frame: Arc<dyn Fn(FrameResult) + Send + Sync>) -> Self {
        Self {
            next_cb: AtomicU32::new(100),
            refs: Mutex::new(HashMap::new()),
            scenes: Mutex::new(Vec::new()),
            uploads: Mutex::new(Vec::new()),
            next_release_fences: Mutex::new(HashMap::new()),
            auto_present: AtomicBool::new(true),
            on_frame,
        }
    }

    pub(super) fn set_next_release_fence(&self, cb: u32, fd: std::os::fd::OwnedFd) {
        self.next_release_fences.lock().unwrap().insert(cb, fd);
    }

    pub(super) fn ref_count(&self, cb: u32) -> i32 {
        *self.refs.lock().unwrap().get(&cb).unwrap_or(&0)
    }

    pub(super) fn seed_cb(&self, cb: u32) {
        self.refs.lock().unwrap().insert(cb, 1);
    }
}

impl DisplayBackend for MockBackend {
    fn create_2d_buffer(&self, _w: i32, _h: i32, _fmt: u32) -> Option<u32> {
        let cb = self.next_cb.fetch_add(1, Ordering::Relaxed);
        self.refs.lock().unwrap().insert(cb, 1);
        Some(cb)
    }

    fn upload_2d_buffer(
        &self,
        cb: u32,
        rect: PixelRect,
        source: ShmSource<'_>,
    ) -> Result<(), ShmUploadError> {
        // Exercise Fd pread bounds validation in host tests just like Android Native2dStore.
        if let ShmSource::Fd {
            fd,
            base_offset,
            src_stride,
        } = source
        {
            let first_off = base_offset + rect.y * src_stride;
            let mut probe = vec![0u8; rect.height * src_stride];
            let mut filled = 0usize;
            while filled < probe.len() {
                let n = rustix::io::pread(fd, &mut probe[filled..], (first_off + filled) as u64)
                    .map_err(|_| ShmUploadError::InvalidSource("shm pread failed"))?;
                if n == 0 {
                    return Err(ShmUploadError::InvalidSource("shm fd truncated"));
                }
                filled += n;
            }
        }
        self.uploads.lock().unwrap().push((cb, rect));
        Ok(())
    }

    fn open_color_buffer(&self, cb: u32) -> bool {
        let mut guard = self.refs.lock().unwrap();
        let entry = guard.entry(cb).or_insert(0);
        if *entry <= 0 {
            return false;
        }
        *entry += 1;
        true
    }

    fn close_color_buffer(&self, cb: u32) {
        let mut guard = self.refs.lock().unwrap();
        if let Some(v) = guard.get_mut(&cb) {
            *v -= 1;
        }
    }

    fn submit_scene(&self, seq: u64, layers: Vec<RosettaComposeLayer>) {
        self.scenes.lock().unwrap().push((seq, layers));
        if !self.auto_present.load(Ordering::SeqCst) {
            return;
        }
        let release_fences = std::mem::take(&mut *self.next_release_fences.lock().unwrap());
        (self.on_frame)(FrameResult::Presented {
            seq,
            vsync_time_ns: seq * 16_666_667,
            release_fences,
        });
    }
}

pub(super) struct MockEvents {
    pub(super) ready: AtomicBool,
    pub(super) active_windows: AtomicI32,
    pub(super) ime_active: AtomicBool,
    pub(super) idle_inhibited: AtomicBool,
    pub(super) clipboard: Mutex<Option<(String, Vec<u8>)>>,
}

impl Default for MockEvents {
    fn default() -> Self {
        Self {
            ready: AtomicBool::new(false),
            active_windows: AtomicI32::new(0),
            ime_active: AtomicBool::new(false),
            idle_inhibited: AtomicBool::new(false),
            clipboard: Mutex::new(None),
        }
    }
}

impl WaylandEvents for MockEvents {
    fn on_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }

    fn on_active_windows(&self, count: i32) {
        self.active_windows.store(count, Ordering::SeqCst);
    }

    fn on_clipboard(&self, mime_type: String, data: Vec<u8>) {
        *self.clipboard.lock().unwrap() = Some((mime_type, data));
    }

    fn on_pointer_lock(&self, _locked: bool) {}

    fn on_ime_state(&self, active: bool, _x: i32, _y: i32, _w: i32, _h: i32) {
        self.ime_active.store(active, Ordering::SeqCst);
    }

    fn on_idle_inhibit(&self, inhibited: bool) {
        self.idle_inhibited.store(inhibited, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct ClientState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    output_name: Option<String>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    syncobj_mgr: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    saw_deprecated_explicit_sync: bool,
    text_input_mgr: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    data_dev_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    xdg_configured: bool,
    toplevel_closed: bool,
    buffer_released: u32,
    keymap_received: bool,
    ime_done_serials: Vec<u32>,
    ime_commits: Vec<String>,
    selection_offer: Option<wl_data_offer::WlDataOffer>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientState {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, 1, qh, ())),
                "wl_output" => {
                    let _out: wl_output::WlOutput = reg.bind(name, version.min(4), qh, ());
                }
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(9), qh, ())),
                "zwp_linux_dmabuf_v1" => {
                    state.dmabuf = Some(reg.bind(name, version.min(4), qh, ()));
                }
                "wp_linux_drm_syncobj_manager_v1" => {
                    state.syncobj_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_linux_explicit_synchronization_v1" => {
                    state.saw_deprecated_explicit_sync = true;
                }
                "zwp_text_input_manager_v3" => {
                    state.text_input_mgr = Some(reg.bind(name, 1, qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_dev_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_name = Some(name);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            state.xdg_configured = true;
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            state.toplevel_closed = true;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.buffer_released += 1;
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap { .. } = event {
            state.keymap_received = true;
        }
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::CommitString { text: Some(t) } => {
                state.ime_commits.push(t);
            }
            zwp_text_input_v3::Event::Done { serial } => state.ime_done_serials.push(serial),
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            state.selection_offer = id;
        }
    }
    wayland_client::event_created_child!(ClientState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

macro_rules! noop_dispatch {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for ClientState {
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

noop_dispatch!(
    wl_compositor::WlCompositor,
    wl_surface::WlSurface,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    xdg_wm_base::XdgWmBase,
    wl_seat::WlSeat,
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer,
    wl_data_source::WlDataSource,
);

pub(super) fn temp_socket_path(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "rosetta-wl-test-{}-{tag}-{n}.sock",
        std::process::id()
    ))
}

pub(super) fn push_ev(buf: &mut Vec<u8>, ev_type: u16, code: u16, value: i32) {
    buf.extend_from_slice(&0i64.to_le_bytes());
    buf.extend_from_slice(&0i64.to_le_bytes());
    buf.extend_from_slice(&ev_type.to_le_bytes());
    buf.extend_from_slice(&code.to_le_bytes());
    buf.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

#[test]
fn end_to_end_shm_direct_scanout_kbvm_ime_clipboard_and_dmabuf() {
    let sock = temp_socket_path("e2e");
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
    assert!(events.ready.load(Ordering::SeqCst));
    server.set_visibility(true);

    // Connect a real Wayland client inside an inner scope so dropping the scope closes the socket.
    {
        let stream = UnixStream::connect(&sock).expect("connect wayland-0");
        let conn = Connection::from_socket(stream).expect("wayland Connection");
        let mut eq = conn.new_event_queue::<ClientState>();
        let qh = eq.handle();
        let mut cs = ClientState::default();
        conn.display().get_registry(&qh, ());
        eq.roundtrip(&mut cs).expect("registry roundtrip");
        // Second roundtrip receives initial events emitted upon binding globals (e.g. wl_output.name).
        eq.roundtrip(&mut cs).expect("bound globals roundtrip");

        assert_eq!(cs.output_name.as_deref(), Some("ASL-1"));
        assert!(
            !cs.saw_deprecated_explicit_sync,
            "deprecated zwp_linux_explicit_synchronization_v1 must never be advertised"
        );
        let comp = cs.compositor.clone().expect("wl_compositor");
        let shm = cs.shm.clone().expect("wl_shm");
        let wm_base = cs.wm_base.clone().expect("xdg_wm_base");
        let seat = cs.seat.clone().expect("wl_seat");
        let dmabuf = cs.dmabuf.clone().expect("zwp_linux_dmabuf_v1");
        let ti_mgr = cs
            .text_input_mgr
            .clone()
            .expect("zwp_text_input_manager_v3");
        let dd_mgr = cs.data_dev_mgr.clone().expect("wl_data_device_manager");

        let _kbd = seat.get_keyboard(&qh, ());
        let _data_dev = dd_mgr.get_data_device(&seat, &qh, ());
        let text_input = ti_mgr.get_text_input(&seat, &qh, ());
        eq.roundtrip(&mut cs).expect("bind seat/ime/clipboard");
        assert!(cs.keymap_received, "kbvm XKB keymap must be sent");

        // Create an xdg_toplevel + 800x600 XRGB8888 wl_shm buffer (opaque fullscreen -> Direct Scanout).
        let surf = comp.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        eq.roundtrip(&mut cs).expect("initial xdg configure");
        assert!(cs.xdg_configured);

        let pixels = vec![0x33u8; 800 * 600 * 4];
        let shm_fd = create_sealed_memfd("test-shm", &pixels).expect("shm memfd");
        let pool = shm.create_pool(shm_fd.as_fd(), pixels.len() as i32, &qh, ());
        let buf = pool.create_buffer(0, 800, 600, 800 * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, i32::MAX, i32::MAX);
        surf.commit();
        eq.roundtrip(&mut cs).expect("2d shm commit");

        assert_eq!(events.active_windows.load(Ordering::SeqCst), 1);
        assert_eq!(
            cs.buffer_released, 1,
            "2D shm wl_buffer releases immediately"
        );
        {
            let scenes = backend.scenes.lock().unwrap();
            let last_scene = scenes.last().expect("scene");
            assert_eq!(last_scene.1.len(), 1);
            assert_ne!(
                last_scene.1[0].flags & ROSETTA_LAYER_FLAG_DIRECT_SCANOUT,
                0,
                "fullscreen opaque single layer must hit Direct Scanout"
            );
        }

        // Test zwp_text_input_v3 serial echo + Android IME commit.
        text_input.enable();
        text_input.set_cursor_rectangle(10, 20, 4, 16);
        text_input.commit();
        eq.roundtrip(&mut cs).expect("ime enable commit");
        assert!(events.ime_active.load(Ordering::SeqCst));
        server.send_ime_commit(String::new(), "你好".into(), true, 0, 0);
        assert!(wait_until(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            !cs.ime_commits.is_empty()
        }));
        assert_eq!(cs.ime_commits, vec!["你好".to_string()]);
        assert_eq!(cs.ime_done_serials, vec![1]);

        // Test host -> client clipboard via pipe.
        server.set_clipboard("text/plain;charset=utf-8".into(), b"hello-rosetta".to_vec());
        assert!(wait_until(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.selection_offer.is_some()
        }));
        let offer = cs.selection_offer.take().unwrap();
        let (rfd, wfd) = rustix::pipe::pipe().expect("pipe");
        offer.receive("text/plain;charset=utf-8".into(), wfd.as_fd());
        drop(wfd);
        eq.roundtrip(&mut cs).expect("receive clipboard");
        let mut pasted = String::new();
        std::fs::File::from(rfd)
            .read_to_string(&mut pasted)
            .expect("read clipboard pipe");
        assert_eq!(pasted, "hello-rosetta");

        // Test 3D dmabuf import, headless supersede release, and ColorBuffer refcount.
        let dma_fd1 = create_sealed_memfd("test-dmabuf-1", &[0u8; 4096]).expect("dmabuf fd 1");
        let dma_fd2 = create_sealed_memfd("test-dmabuf-2", &[0u8; 4096]).expect("dmabuf fd 2");
        let (cb_3d_1, cb_3d_2) = (777u32, 778u32);
        backend.seed_cb(cb_3d_1);
        backend.seed_cb(cb_3d_2);
        gpu_reg
            .register_fd(dma_fd1.as_fd(), cb_3d_1)
            .expect("register dmabuf 1");
        gpu_reg
            .register_fd(dma_fd2.as_fd(), cb_3d_2)
            .expect("register dmabuf 2");
        let p1 = dmabuf.create_params(&qh, ());
        p1.add(dma_fd1.as_fd(), 0, 0, 800 * 4, 0, 0);
        let dma_buf1 = p1.create_immed(
            800,
            600,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        let p2 = dmabuf.create_params(&qh, ());
        p2.add(dma_fd2.as_fd(), 0, 0, 800 * 4, 0, 0);
        let dma_buf2 = p2.create_immed(
            800,
            600,
            DRM_FORMAT_ABGR8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        eq.roundtrip(&mut cs).expect("create_immed dmabufs");
        assert_eq!(backend.ref_count(cb_3d_1), 2);
        // Hide output and supersede dma_buf1 with dma_buf2: dma_buf1 must release immediately.
        server.set_visibility(false);
        let before_rel = cs.buffer_released;
        surf.attach(Some(&dma_buf1), 0, 0);
        surf.commit();
        surf.attach(Some(&dma_buf2), 0, 0);
        surf.commit();
        eq.roundtrip(&mut cs).expect("headless 3d supersede");
        assert_eq!(
            cs.buffer_released,
            before_rel + 1,
            "superseded 3D dmabuf must release immediately when output is hidden"
        );
        // Test kbvm LeftAlt + F4 shortcut sends xdg_toplevel.close() while mapped.
        let mut key_batch = Vec::new();
        push_ev(&mut key_batch, EV_KEY, 56, 1); // KEY_LEFTALT down
        push_ev(&mut key_batch, EV_SYN, SYN_REPORT, 0);
        push_ev(&mut key_batch, EV_KEY, KEY_F4 as u16, 1); // F4 down -> close
        push_ev(&mut key_batch, EV_SYN, SYN_REPORT, 0);
        server.send_input_events(key_batch);
        assert!(wait_until(Duration::from_secs(1), || {
            let _ = eq.roundtrip(&mut cs);
            cs.toplevel_closed
        }));

        // Detach and destroy 3D dmabuf buffers to verify refcounts return to 1.
        surf.attach(None, 0, 0);
        surf.commit();
        dma_buf1.destroy();
        dma_buf2.destroy();
        eq.roundtrip(&mut cs).expect("destroy dmabuf wl_buffers");
        assert_eq!(backend.ref_count(cb_3d_1), 1);
        assert_eq!(backend.ref_count(cb_3d_2), 1);
        server.set_visibility(true);
    }

    assert!(wait_until(Duration::from_secs(1), || {
        events.active_windows.load(Ordering::SeqCst) == 0
            && !events.ime_active.load(Ordering::SeqCst)
    }));
    server.stop();
    assert!(!events.ready.load(Ordering::SeqCst));
}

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
