//! Wayland zero-copy presentation via standard `zwp_linux_dmabuf_v1` and
//! `wp_linux_drm_syncobj_v1` (with standard `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` fallback when an
//! external compositor does not advertise `wp_linux_drm_syncobj_manager_v1`).

mod listeners;
mod slot;

pub(super) use slot::Slot;

use self::listeners::{
    CALLBACK_LISTENER, DMABUF_LISTENER, DmabufCaps, REGISTRY_LISTENER, RegistryBind,
};
use super::{
    syncobj::SurfaceSync,
    wayland_client::{WL_EGL_WINDOW_VERSION, WaylandClient, WlArgument, WlEglWindow},
};
use std::{
    error::Error,
    ffi::c_void,
    os::fd::{AsFd, OwnedFd},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) struct Display {
    client: &'static WaylandClient,
    wl_display: *mut c_void,
    queue: *mut c_void,
    display_wrapper: *mut c_void,
    surface_wrapper: *mut c_void,
    surface_version: u32,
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
        let registry = unsafe {
            (self.client.proxy_set_queue)(self.display_wrapper, self.queue);
            (self.client.proxy_set_queue)(self.surface_wrapper, self.queue);
            self.surface_version = (self.client.proxy_get_version)(surface);
            let mut args = [WlArgument { o: ptr::null_mut() }];
            (self.client.proxy_marshal_array_constructor_versioned)(
                self.display_wrapper,
                1,
                args.as_mut_ptr(),
                self.client.wl_registry_interface,
                1,
            )
        };
        if registry.is_null() {
            return Err("wl_display_get_registry failed".into());
        }
        let mut bind = RegistryBind {
            client: self.client,
            dmabuf: ptr::null_mut(),
            dmabuf_version: 0,
            syncobj_manager: ptr::null_mut(),
        };
        // SAFETY: registry belongs to our private queue; roundtrip_queue runs synchronously and
        // registry is destroyed before `bind` leaves scope so no later event can touch it.
        let roundtrip = unsafe {
            (self.client.proxy_add_listener)(
                registry,
                REGISTRY_LISTENER.0.as_ptr(),
                ptr::from_mut(&mut bind).cast(),
            );
            let r = (self.client.display_roundtrip_queue)(self.wl_display, self.queue);
            (self.client.proxy_destroy)(registry);
            r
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

    pub fn interval(&mut self, value: i32) {
        self.interval = value.max(0);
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
        // wl_surface v5+ forbids non-zero (x, y) in attach; use wl_surface::offset (opcode 10).
        let (attach_dx, attach_dy) = if self.surface_version >= 5 {
            (0, 0)
        } else {
            (dx, dy)
        };
        let mut attach_args = [
            WlArgument { o: slot.wl_buffer },
            WlArgument { i: attach_dx },
            WlArgument { i: attach_dy },
        ];
        // SAFETY: wl_surface::attach is opcode 1 ("oii"); wl_surface::offset is opcode 10 ("ii") on v5+.
        unsafe {
            (self.client.proxy_marshal_array)(self.surface_wrapper, 1, attach_args.as_mut_ptr());
            if self.surface_version >= 5 && (dx != 0 || dy != 0) {
                let mut offset_args = [WlArgument { i: dx }, WlArgument { i: dy }];
                (self.client.proxy_marshal_array)(
                    self.surface_wrapper,
                    10,
                    offset_args.as_mut_ptr(),
                );
            }
        }
        if let (Some(ss), Some(sync)) = (self.surface_sync.as_ref(), slot.sync.as_mut()) {
            ss.submit_slot(sync, fence)?;
        } else if let Some(fence) = fence {
            slot.buffer.import_write_sync_file(fence.as_fd())?;
        }
        self.emit_damage(slot.size, damage);
        if self.interval > 0 {
            self.request_frame_callback();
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

    fn emit_damage(&self, size: (u16, u16), damage: Option<&[i32]>) {
        // wl_surface::damage_buffer (opcode 9) requires wl_surface v4+; fallback to damage (opcode 2).
        let damage_opcode = if self.surface_version >= 4 { 9 } else { 2 };
        let mut emitted_damage = false;
        if let Some(rects) = damage
            && !rects.is_empty()
        {
            let buf_w = i32::from(size.0);
            let buf_h = i32::from(size.1);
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
    }

    fn request_frame_callback(&self) {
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
