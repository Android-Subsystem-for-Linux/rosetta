//! Shared host-side Wayland test harness (`MockBackend`, `MockEvents`, `ClientState`, and input /
//! synchronization helpers) reused by all `wayland::tests*` integration test modules.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1,
    wp_linux_drm_syncobj_timeline_v1,
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1;
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::bridge::{DisplayBackend, FrameResult, RosettaComposeLayer, ShmSource, ShmUploadError};
use crate::pixel::PixelRect;

use super::WaylandEvents;

pub(super) struct MockBackend {
    next_cb: AtomicU32,
    pub(super) refs: Mutex<HashMap<u32, i32>>,
    pub(super) scenes: Mutex<Vec<(u64, Vec<RosettaComposeLayer>)>>,
    pub(super) uploads: Mutex<Vec<(u32, PixelRect)>>,
    next_release_fences: Mutex<HashMap<u32, std::os::fd::OwnedFd>>,
    pub(super) auto_present: AtomicBool,
    pub(super) fail_next_upload: AtomicBool,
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
            fail_next_upload: AtomicBool::new(false),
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
        if self.fail_next_upload.swap(false, Ordering::SeqCst) {
            return Err(ShmUploadError::Backend("injected upload failure".into()));
        }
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
    pub(super) pointer_locked: AtomicBool,
    pub(super) ime_active: AtomicBool,
    pub(super) idle_inhibited: AtomicBool,
    pub(super) clipboard: Mutex<Option<(String, Vec<u8>)>>,
}

impl Default for MockEvents {
    fn default() -> Self {
        Self {
            ready: AtomicBool::new(false),
            active_windows: AtomicI32::new(0),
            pointer_locked: AtomicBool::new(false),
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

    fn on_pointer_lock(&self, locked: bool) {
        self.pointer_locked.store(locked, Ordering::SeqCst);
    }

    fn on_ime_state(&self, active: bool, _x: i32, _y: i32, _w: i32, _h: i32) {
        self.ime_active.store(active, Ordering::SeqCst);
    }

    fn on_idle_inhibit(&self, inhibited: bool) {
        self.idle_inhibited.store(inhibited, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(super) struct ClientState {
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    pub(super) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub(super) shm: Option<wl_shm::WlShm>,
    pub(super) spb: Option<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
    pub(super) output_name: Option<String>,
    pub(super) wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pub(super) dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    pub(super) syncobj_mgr: Option<wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1>,
    pub(super) saw_deprecated_explicit_sync: bool,
    pub(super) text_input_mgr: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    pub(super) data_dev_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub(super) xdg_configured: bool,
    pub(super) toplevel_closed: bool,
    pub(super) buffer_released: u32,
    pub(super) keymap_received: bool,
    pub(super) key_events: Vec<(u32, u32)>,
    pub(super) surface_enters: u32,
    pub(super) surface_leaves: u32,
    pub(super) ime_done_serials: Vec<u32>,
    pub(super) ime_commits: Vec<String>,
    pub(super) selection_offer: Option<wl_data_offer::WlDataOffer>,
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
                "wl_subcompositor" => {
                    state.subcompositor = Some(reg.bind(name, 1, qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, 1, qh, ())),
                "wp_single_pixel_buffer_manager_v1" => {
                    state.spb = Some(reg.bind(name, 1, qh, ()));
                }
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
        match event {
            wl_keyboard::Event::Keymap { .. } => state.keymap_received = true,
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => state.key_events.push((key, key_state.into())),
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { .. } => state.surface_enters += 1,
            wl_surface::Event::Leave { .. } => state.surface_leaves += 1,
            _ => {}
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
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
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
