//! Wayland zero-copy presentation via standard `zwp_linux_dmabuf_v1` and
//! `wp_linux_drm_syncobj_v1` (with standard `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` fallback when an
//! external compositor does not advertise `wp_linux_drm_syncobj_manager_v1`).
use super::{
    bridge::sys,
    native::Buffer,
    syncobj::{SlotSync, SurfaceSync, timeline_wait},
    wayland_client::{
        DMA_BUF_IOCTL_IMPORT_SYNC_FILE, DMA_BUF_SYNC_WRITE, DmaBufImportSyncFile, Listener,
        WL_EGL_WINDOW_VERSION, WaylandClient, WlArgument, WlEglWindow,
    },
};
use std::{
    error::Error,
    ffi::{CStr, c_char, c_void},
    io,
    os::fd::{AsRawFd, OwnedFd},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
// Lazy upper bound on Wayland EGL swapchain buffers: Tier 1 ASurfaceControl @ 120 Hz can pin
// 1 displayed + up to 2 submitted transactions in SurfaceFlinger + 1 latest pending commit +
// 1 current draw buffer, needing a 6th slot to keep immediate/mailbox unthrottled without
// stalling on ASurfaceTransaction_OnComplete. Low-rate and Tier 2 clients stop at 2-4 slots.
const MAX_SWAPCHAIN_SLOTS: usize = 6;

struct DmabufCaps {
    supports_invalid_rgba: AtomicBool,
    supports_linear_rgba: AtomicBool,
}

unsafe extern "C" fn dmabuf_format(_data: *mut c_void, _dmabuf: *mut c_void, _format: u32) {}

unsafe extern "C" fn dmabuf_modifier(
    data: *mut c_void,
    _dmabuf: *mut c_void,
    format: u32,
    modifier_hi: u32,
    modifier_lo: u32,
) {
    if data.is_null() || format != sys::ASL_DRM_RGBA {
        return;
    }
    // SAFETY: `data` points to `Display`'s `Arc<DmabufCaps>` alive until `dmabuf` is destroyed.
    let caps = unsafe { &*data.cast::<DmabufCaps>() };
    let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
    if modifier == DRM_FORMAT_MOD_INVALID {
        caps.supports_invalid_rgba.store(true, Ordering::Release);
    } else if modifier == DRM_FORMAT_MOD_LINEAR {
        caps.supports_linear_rgba.store(true, Ordering::Release);
    }
}

static DMABUF_LISTENER: Listener<2> = Listener([
    dmabuf_format as *const c_void,
    dmabuf_modifier as *const c_void,
]);

struct RegistryBind {
    client: &'static WaylandClient,
    dmabuf: *mut c_void,
    dmabuf_version: u32,
    syncobj_manager: *mut c_void,
}

unsafe extern "C" fn registry_global(
    data: *mut c_void,
    registry: *mut c_void,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    if data.is_null() || interface.is_null() {
        return;
    }
    // SAFETY: Wayland passes a valid NUL-terminated global interface name and our RegistryBind.
    let iface = unsafe { CStr::from_ptr(interface) };
    // SAFETY: data points to RegistryBind live on the stack for the duration of roundtrip_queue.
    let state = unsafe { &mut *data.cast::<RegistryBind>() };
    if iface == c"zwp_linux_dmabuf_v1" && version >= 2 && state.dmabuf.is_null() {
        let bind_version = version.min(3);
        let mut args = [
            WlArgument { u: name },
            WlArgument { s: interface },
            WlArgument { u: bind_version },
            WlArgument { o: ptr::null_mut() },
        ];
        // SAFETY: wl_registry::bind is opcode 0 with signature "usun".
        state.dmabuf = unsafe {
            (state.client.proxy_marshal_array_constructor_versioned)(
                registry,
                0,
                args.as_mut_ptr(),
                &*state.client.dmabuf_interface,
                bind_version,
            )
        };
        state.dmabuf_version = bind_version;
    } else if iface == c"wp_linux_drm_syncobj_manager_v1"
        && version >= 1
        && state.syncobj_manager.is_null()
    {
        let mut args = [
            WlArgument { u: name },
            WlArgument { s: interface },
            WlArgument { u: 1 },
            WlArgument { o: ptr::null_mut() },
        ];
        // SAFETY: wl_registry::bind is opcode 0 with signature "usun".
        state.syncobj_manager = unsafe {
            (state.client.proxy_marshal_array_constructor_versioned)(
                registry,
                0,
                args.as_mut_ptr(),
                &*state.client.syncobj_manager_interface,
                1,
            )
        };
    }
}

unsafe extern "C" fn registry_global_remove(
    _data: *mut c_void,
    _registry: *mut c_void,
    _name: u32,
) {
}

static REGISTRY_LISTENER: Listener<2> = Listener([
    registry_global as *const c_void,
    registry_global_remove as *const c_void,
]);

unsafe extern "C" fn buffer_release(data: *mut c_void, _buffer: *mut c_void) {
    if !data.is_null() {
        // SAFETY: data points to the slot's boxed AtomicBool retained until buffer destruction.
        let busy = unsafe { &*data.cast::<AtomicBool>() };
        busy.store(false, Ordering::Release);
    }
}

static BUFFER_LISTENER: Listener<1> = Listener([buffer_release as *const c_void]);

unsafe extern "C" fn frame_done(data: *mut c_void, callback: *mut c_void, _time: u32) {
    if !data.is_null() {
        // SAFETY: data points to WaylandDisplay's Arc<AtomicPtr<c_void>> alive until drop.
        let slot = unsafe { &*data.cast::<AtomicPtr<c_void>>() };
        let _ = slot.compare_exchange(
            callback,
            ptr::null_mut(),
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
    if let Ok(client) = WaylandClient::get()
        && !callback.is_null()
    {
        // SAFETY: wl_callback is destroyed on its done event per Wayland protocol.
        unsafe { (client.proxy_destroy)(callback) };
    }
}

static CALLBACK_LISTENER: Listener<1> = Listener([frame_done as *const c_void]);

pub(super) struct Slot {
    pub buffer: Buffer,
    pub size: (u16, u16),
    pub last_submitted: Option<u64>,
    wl_buffer: *mut c_void,
    busy: Arc<AtomicBool>,
    sync: Option<SlotSync>,
}

pub(super) struct Display {
    client: &'static WaylandClient,
    wl_display: *mut c_void,
    queue: *mut c_void,
    display_wrapper: *mut c_void,
    surface_wrapper: *mut c_void,
    surface_version: u32,
    registry: *mut c_void,
    dmabuf: *mut c_void,
    dmabuf_version: u32,
    dmabuf_caps: Arc<DmabufCaps>,
    prefer_linear: bool,
    syncobj_manager: *mut c_void,
    surface_sync: Option<SurfaceSync>,
    egl_window: *mut WlEglWindow,
    interval: i32,
    frame_cb: Arc<AtomicPtr<c_void>>,
}

impl Display {
    pub fn open(wl_display: *mut c_void, wl_egl_window: *mut c_void) -> Result<Self> {
        if wl_display.is_null() || wl_egl_window.is_null() {
            return Err("Wayland display or wl_egl_window is null".into());
        }
        let client = WaylandClient::get()?;
        let egl_window = wl_egl_window.cast::<WlEglWindow>();
        // SAFETY: EGL_KHR_platform_wayland guarantees a valid wl_egl_window struct.
        let (version, surface) = unsafe { ((*egl_window).version, (*egl_window).surface) };
        if version != WL_EGL_WINDOW_VERSION {
            return Err(format!("unsupported wl_egl_window version {version}").into());
        }
        if surface.is_null() {
            return Err("wl_egl_window has a null wl_surface".into());
        }
        // SAFETY: wl_display is a live Wayland client connection.
        let queue = unsafe { (client.display_create_queue)(wl_display) };
        if queue.is_null() {
            return Err("wl_display_create_queue failed".into());
        }
        let mut display = Self {
            client,
            wl_display,
            queue,
            display_wrapper: ptr::null_mut(),
            surface_wrapper: ptr::null_mut(),
            surface_version: 0,
            registry: ptr::null_mut(),
            dmabuf: ptr::null_mut(),
            dmabuf_version: 0,
            dmabuf_caps: Arc::new(DmabufCaps {
                supports_invalid_rgba: AtomicBool::new(false),
                supports_linear_rgba: AtomicBool::new(false),
            }),
            prefer_linear: false,
            syncobj_manager: ptr::null_mut(),
            surface_sync: None,
            egl_window,
            interval: 1,
            frame_cb: Arc::new(AtomicPtr::new(ptr::null_mut())),
        };
        display.bind_protocol(surface)?;
        Ok(display)
    }

    fn bind_protocol(&mut self, surface: *mut c_void) -> Result<()> {
        // SAFETY: wrappers isolate our registry and surface events onto our private queue.
        self.display_wrapper = unsafe { (self.client.proxy_create_wrapper)(self.wl_display) };
        // SAFETY: surface is validated non-null by open().
        self.surface_wrapper = unsafe { (self.client.proxy_create_wrapper)(surface) };
        if self.display_wrapper.is_null() || self.surface_wrapper.is_null() {
            return Err("wl_proxy_create_wrapper failed".into());
        }
        // SAFETY: both wrappers are newly created and belong exclusively to this Display.
        unsafe {
            (self.client.proxy_set_queue)(self.display_wrapper, self.queue);
            (self.client.proxy_set_queue)(self.surface_wrapper, self.queue);
            self.surface_version = (self.client.proxy_get_version)(surface);
            let mut args = [WlArgument { o: ptr::null_mut() }];
            self.registry = (self.client.proxy_marshal_array_constructor_versioned)(
                self.display_wrapper,
                1,
                args.as_mut_ptr(),
                self.client.wl_registry_interface,
                1,
            );
        }
        if self.registry.is_null() {
            return Err("wl_display_get_registry failed".into());
        }
        let mut bind = RegistryBind {
            client: self.client,
            dmabuf: ptr::null_mut(),
            dmabuf_version: 0,
            syncobj_manager: ptr::null_mut(),
        };
        // SAFETY: registry belongs to our private queue; roundtrip_queue runs synchronously.
        let roundtrip = unsafe {
            (self.client.proxy_add_listener)(
                self.registry,
                REGISTRY_LISTENER.0.as_ptr(),
                ptr::from_mut(&mut bind).cast(),
            );
            (self.client.display_roundtrip_queue)(self.wl_display, self.queue)
        };
        self.dmabuf = bind.dmabuf;
        self.dmabuf_version = bind.dmabuf_version;
        self.syncobj_manager = bind.syncobj_manager;
        if roundtrip < 0 || self.dmabuf.is_null() {
            return Err("Wayland compositor does not advertise zwp_linux_dmabuf_v1 (>= v2)".into());
        }
        if self.dmabuf_version >= 3 {
            // SAFETY: `dmabuf_caps` lives in `self` until `Drop` destroys `self.dmabuf`.
            unsafe {
                (self.client.proxy_add_listener)(
                    self.dmabuf,
                    DMABUF_LISTENER.0.as_ptr(),
                    Arc::as_ptr(&self.dmabuf_caps) as *mut c_void,
                );
                let _ = (self.client.display_roundtrip_queue)(self.wl_display, self.queue);
            }
            let has_invalid = self
                .dmabuf_caps
                .supports_invalid_rgba
                .load(Ordering::Acquire);
            let has_linear = self
                .dmabuf_caps
                .supports_linear_rgba
                .load(Ordering::Acquire);
            self.prefer_linear = !has_invalid && has_linear;
        }
        self.surface_sync =
            SurfaceSync::try_new(self.client, self.syncobj_manager, self.surface_wrapper);
        Ok(())
    }

    pub fn prefer_linear(&self) -> bool {
        self.prefer_linear
    }

    pub fn size(&self) -> (u16, u16) {
        // SAFETY: the owning EGL surface keeps wl_egl_window valid across swaps.
        let (w, h) = unsafe { ((*self.egl_window).width, (*self.egl_window).height) };
        (
            w.clamp(1, i32::from(u16::MAX)) as u16,
            h.clamp(1, i32::from(u16::MAX)) as u16,
        )
    }

    pub fn slot(&self, buffer: Buffer) -> Result<Slot> {
        let size = self.size();
        let stride = u32::from(size.0) * 4;
        let busy = Arc::new(AtomicBool::new(false));
        let sync = self
            .surface_sync
            .as_ref()
            .map(SurfaceSync::create_slot)
            .transpose()?;

        let mut create_params_args = [WlArgument { o: ptr::null_mut() }];
        // SAFETY: zwp_linux_dmabuf_v1::create_params is opcode 1 ("n").
        let params = unsafe {
            (self.client.proxy_marshal_array_constructor_versioned)(
                self.dmabuf,
                1,
                create_params_args.as_mut_ptr(),
                &*self.client.params_interface,
                self.dmabuf_version,
            )
        };
        if params.is_null() {
            if let (Some(ss), Some(s)) = (self.surface_sync.as_ref(), sync.as_ref()) {
                ss.destroy_slot(s);
            }
            return Err("zwp_linux_dmabuf_v1::create_params failed".into());
        }

        let modifier = if buffer.is_linear() {
            DRM_FORMAT_MOD_LINEAR
        } else {
            DRM_FORMAT_MOD_INVALID
        };
        let mut add_args = [
            WlArgument {
                h: buffer.dmabuf_fd().as_raw_fd(),
            },
            WlArgument { u: 0 }, // plane_idx
            WlArgument { u: 0 }, // offset
            WlArgument { u: stride },
            WlArgument {
                u: (modifier >> 32) as u32,
            },
            WlArgument { u: modifier as u32 },
        ];
        let mut immed_args = [
            WlArgument { o: ptr::null_mut() },
            WlArgument {
                i: i32::from(size.0),
            },
            WlArgument {
                i: i32::from(size.1),
            },
            WlArgument {
                u: buffer.drm_format(),
            },
            WlArgument { u: 0 }, // flags
        ];
        // SAFETY: zwp_linux_buffer_params_v1::add (opcode 1, "huuuuu") dups the FD before returning;
        // create_immed (opcode 3, "2niiuu") creates wl_buffer immediately; destroy (opcode 0) frees params.
        let wl_buffer = unsafe {
            (self.client.proxy_marshal_array)(params, 1, add_args.as_mut_ptr());
            let wl_buffer = (self.client.proxy_marshal_array_constructor_versioned)(
                params,
                3,
                immed_args.as_mut_ptr(),
                self.client.wl_buffer_interface,
                1,
            );
            (self.client.proxy_marshal_array)(params, 0, ptr::null_mut());
            (self.client.proxy_destroy)(params);
            wl_buffer
        };
        if wl_buffer.is_null() {
            if let (Some(ss), Some(s)) = (self.surface_sync.as_ref(), sync.as_ref()) {
                ss.destroy_slot(s);
            }
            return Err("zwp_linux_buffer_params_v1::create_immed failed".into());
        }
        // SAFETY: wl_buffer inherits our private queue; busy stays pinned in Slot until destroy.
        unsafe {
            (self.client.proxy_add_listener)(
                wl_buffer,
                BUFFER_LISTENER.0.as_ptr(),
                Arc::as_ptr(&busy) as *mut c_void,
            );
        }
        Ok(Slot {
            buffer,
            size,
            last_submitted: None,
            wl_buffer,
            busy,
            sync,
        })
    }

    pub fn release(&self, slot: &Slot) {
        if let (Some(ss), Some(s)) = (self.surface_sync.as_ref(), slot.sync.as_ref()) {
            ss.destroy_slot(s);
        }
        // SAFETY: wl_buffer::destroy is opcode 0 on a live wl_buffer proxy.
        unsafe {
            (self.client.proxy_marshal_array)(slot.wl_buffer, 0, ptr::null_mut());
            (self.client.proxy_destroy)(slot.wl_buffer);
        }
    }

    pub fn interval(&mut self, value: i32) {
        self.interval = value.max(0);
    }

    pub fn available(&mut self, slots: &mut [Slot], current: usize) -> Result<usize> {
        self.dispatch_pending()?;
        if self.interval > 0 {
            while !self.frame_cb.load(Ordering::Acquire).is_null() {
                self.dispatch_blocking()?;
            }
        }
        if let Some(ss) = self.surface_sync.as_ref() {
            return Self::available_syncobj(ss.drm_fd(), slots, current);
        }
        loop {
            if let Some(i) = slots
                .iter()
                .enumerate()
                .position(|(i, s)| i != current && !s.busy.load(Ordering::Acquire))
            {
                return Ok(i);
            }
            if slots.len() < MAX_SWAPCHAIN_SLOTS {
                return Ok(slots.len());
            }
            self.dispatch_blocking()?;
        }
    }

    fn available_syncobj(
        drm_fd: std::os::fd::BorrowedFd<'_>,
        slots: &mut [Slot],
        current: usize,
    ) -> Result<usize> {
        let mut wait_indices = [0usize; MAX_SWAPCHAIN_SLOTS];
        let mut wait_handles = [0u32; MAX_SWAPCHAIN_SLOTS];
        let mut wait_points = [0u64; MAX_SWAPCHAIN_SLOTS];
        let mut wait_len = 0usize;
        for (i, slot) in slots.iter_mut().enumerate() {
            if i == current {
                continue;
            }
            let Some(sync) = slot.sync.as_mut() else {
                if !slot.busy.load(Ordering::Acquire) {
                    return Ok(i);
                }
                continue;
            };
            if !sync.pending_release {
                return Ok(i);
            }
            if timeline_wait(drm_fd, &[sync.release_handle], &[sync.release_point], 0)?.is_some() {
                sync.pending_release = false;
                return Ok(i);
            }
            if wait_len < MAX_SWAPCHAIN_SLOTS {
                wait_indices[wait_len] = i;
                wait_handles[wait_len] = sync.release_handle;
                wait_points[wait_len] = sync.release_point;
                wait_len += 1;
            }
        }
        if slots.len() < MAX_SWAPCHAIN_SLOTS {
            return Ok(slots.len());
        }
        if wait_len == 0 {
            return Ok(0);
        }
        if let Some(first) = timeline_wait(
            drm_fd,
            &wait_handles[..wait_len],
            &wait_points[..wait_len],
            i64::MAX,
        )? {
            let idx = wait_indices[first];
            if let Some(sync) = slots[idx].sync.as_mut() {
                sync.pending_release = false;
            }
            return Ok(idx);
        }
        Ok(wait_indices[0])
    }

    pub fn submit(
        &mut self,
        slot: &mut Slot,
        fence: Option<OwnedFd>,
        damage: Option<&[i32]>,
    ) -> Result<()> {
        // SAFETY: wl_egl_window stays valid for the lifetime of the EGLWindowSurface.
        let (dx, dy) = unsafe {
            let dx = (*self.egl_window).dx;
            let dy = (*self.egl_window).dy;
            (*self.egl_window).dx = 0;
            (*self.egl_window).dy = 0;
            (*self.egl_window).attached_width = i32::from(slot.size.0);
            (*self.egl_window).attached_height = i32::from(slot.size.1);
            (dx, dy)
        };
        let mut attach_args = [
            WlArgument { o: slot.wl_buffer },
            WlArgument { i: dx },
            WlArgument { i: dy },
        ];
        // SAFETY: wl_surface::attach is opcode 1 ("oii").
        unsafe {
            (self.client.proxy_marshal_array)(self.surface_wrapper, 1, attach_args.as_mut_ptr());
        }
        if let (Some(ss), Some(sync)) = (self.surface_sync.as_ref(), slot.sync.as_mut()) {
            ss.submit_slot(sync, fence)?;
        } else if let Some(fence) = fence {
            let mut import = DmaBufImportSyncFile {
                flags: DMA_BUF_SYNC_WRITE,
                fd: fence.as_raw_fd(),
            };
            // SAFETY: slot.buffer.dmabuf_fd() is a live PRIME dma-buf FD and import matches Linux's
            // dma_buf_import_sync_file ABI for DMA_BUF_IOCTL_IMPORT_SYNC_FILE.
            let ret = unsafe {
                libc::ioctl(
                    slot.buffer.dmabuf_fd().as_raw_fd(),
                    DMA_BUF_IOCTL_IMPORT_SYNC_FILE as _,
                    &raw mut import,
                )
            };
            if ret < 0 {
                return Err(format!(
                    "DMA_BUF_IOCTL_IMPORT_SYNC_FILE failed: {}",
                    io::Error::last_os_error()
                )
                .into());
            }
        }
        // wl_surface::damage_buffer (opcode 9) requires wl_surface v4+; fallback to damage (opcode 2).
        let damage_opcode = if self.surface_version >= 4 { 9 } else { 2 };
        let mut emitted_damage = false;
        if let Some(rects) = damage
            && !rects.is_empty()
        {
            let buf_w = i32::from(slot.size.0);
            let buf_h = i32::from(slot.size.1);
            for rect in rects.as_chunks::<4>().0 {
                let (x, y, w, h) = (rect[0], rect[1], rect[2], rect[3]);
                if w <= 0 || h <= 0 {
                    continue;
                }
                // EGL_KHR_swap_buffers_with_damage uses bottom-left origin; Wayland uses top-left.
                let wl_y = buf_h.saturating_sub(y.saturating_add(h));
                let x0 = x.clamp(0, buf_w);
                let y0 = wl_y.clamp(0, buf_h);
                let x1 = x.saturating_add(w).clamp(0, buf_w);
                let y1 = wl_y.saturating_add(h).clamp(0, buf_h);
                let cw = x1 - x0;
                let ch = y1 - y0;
                if cw <= 0 || ch <= 0 {
                    continue;
                }
                let mut damage_args = [
                    WlArgument { i: x0 },
                    WlArgument { i: y0 },
                    WlArgument { i: cw },
                    WlArgument { i: ch },
                ];
                // SAFETY: both damage opcodes take four i32 arguments ("iiii").
                unsafe {
                    (self.client.proxy_marshal_array)(
                        self.surface_wrapper,
                        damage_opcode,
                        damage_args.as_mut_ptr(),
                    );
                }
                emitted_damage = true;
            }
        }
        if !emitted_damage {
            let mut damage_args = [
                WlArgument { i: 0 },
                WlArgument { i: 0 },
                WlArgument { i: i32::MAX },
                WlArgument { i: i32::MAX },
            ];
            // SAFETY: both damage opcodes take four i32 arguments ("iiii").
            unsafe {
                (self.client.proxy_marshal_array)(
                    self.surface_wrapper,
                    damage_opcode,
                    damage_args.as_mut_ptr(),
                );
            }
        }
        if self.interval > 0 {
            let old = self.frame_cb.swap(ptr::null_mut(), Ordering::AcqRel);
            if !old.is_null() {
                // SAFETY: destroying any superseded pending wl_callback before creating a new one.
                unsafe { (self.client.proxy_destroy)(old) };
            }
            let mut frame_args = [WlArgument { o: ptr::null_mut() }];
            // SAFETY: wl_surface::frame is opcode 3 ("n"), returning a wl_callback on our queue.
            let cb = unsafe {
                (self.client.proxy_marshal_array_constructor_versioned)(
                    self.surface_wrapper,
                    3,
                    frame_args.as_mut_ptr(),
                    self.client.wl_callback_interface,
                    1,
                )
            };
            if !cb.is_null() {
                self.frame_cb.store(cb, Ordering::Release);
                // SAFETY: frame_cb lives in Display until Drop destroys any remaining callback.
                unsafe {
                    (self.client.proxy_add_listener)(
                        cb,
                        CALLBACK_LISTENER.0.as_ptr(),
                        Arc::as_ptr(&self.frame_cb) as *mut c_void,
                    );
                }
            }
        }
        slot.busy.store(true, Ordering::Release);
        // SAFETY: wl_surface::commit is opcode 6 ("").
        unsafe {
            (self.client.proxy_marshal_array)(self.surface_wrapper, 6, ptr::null_mut());
            if (self.client.display_flush)(self.wl_display) < 0 {
                return Err("wl_display_flush failed".into());
            }
        }
        Ok(())
    }

    fn dispatch_pending(&self) -> Result<()> {
        // SAFETY: wl_display and queue are live and owned by this Display.
        if unsafe { (self.client.display_dispatch_queue_pending)(self.wl_display, self.queue) } < 0
        {
            return Err("wl_display_dispatch_queue_pending failed".into());
        }
        Ok(())
    }

    fn dispatch_blocking(&self) -> Result<()> {
        // SAFETY: flushes outgoing requests before blocking for release/frame events on our queue.
        unsafe {
            if (self.client.display_flush)(self.wl_display) < 0 {
                return Err("wl_display_flush failed".into());
            }
            if (self.client.display_dispatch_queue)(self.wl_display, self.queue) < 0 {
                return Err("wl_display_dispatch_queue failed".into());
            }
        }
        Ok(())
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // Destroy SurfaceSync proxy while our private event queue is still alive.
        self.surface_sync = None;
        // SAFETY: destroy all non-null proxies bound to our private queue before the queue itself.
        unsafe {
            let cb = self.frame_cb.swap(ptr::null_mut(), Ordering::AcqRel);
            if !cb.is_null() {
                (self.client.proxy_destroy)(cb);
            }
            if !self.syncobj_manager.is_null() {
                (self.client.proxy_marshal_array)(self.syncobj_manager, 0, ptr::null_mut());
                (self.client.proxy_destroy)(self.syncobj_manager);
            }
            if !self.dmabuf.is_null() {
                (self.client.proxy_marshal_array)(self.dmabuf, 0, ptr::null_mut());
                (self.client.proxy_destroy)(self.dmabuf);
            }
            if !self.registry.is_null() {
                (self.client.proxy_destroy)(self.registry);
            }
            if !self.surface_wrapper.is_null() {
                (self.client.proxy_wrapper_destroy)(self.surface_wrapper);
            }
            if !self.display_wrapper.is_null() {
                (self.client.proxy_wrapper_destroy)(self.display_wrapper);
            }
            (self.client.event_queue_destroy)(self.queue);
        }
    }
}
