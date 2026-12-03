//! Wayland zero-copy presentation via `zwp_rosetta_gfxstream_v1`.
use super::native::Buffer;
use libloading::Library;
use std::{
    error::Error,
    ffi::{CStr, c_char, c_int, c_void},
    os::fd::{AsRawFd, OwnedFd},
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const WL_EGL_WINDOW_VERSION: isize = 3;

/// Frozen Wayland `wayland-egl-backend.h` ABI (`WL_EGL_WINDOW_VERSION == 3`).
#[repr(C)]
struct WlEglWindow {
    version: isize,
    width: c_int,
    height: c_int,
    dx: c_int,
    dy: c_int,
    attached_width: c_int,
    attached_height: c_int,
    driver_private: *mut c_void,
    resize_callback: Option<unsafe extern "C" fn(*mut WlEglWindow, *mut c_void)>,
    destroy_window_callback: Option<unsafe extern "C" fn(*mut c_void)>,
    surface: *mut c_void,
}

#[repr(C)]
struct WlMessage {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const WlInterface,
}

#[repr(C)]
struct WlInterface {
    name: *const c_char,
    version: c_int,
    method_count: c_int,
    methods: *const WlMessage,
    event_count: c_int,
    events: *const WlMessage,
}

// SAFETY: WlInterface describes immutable protocol metadata initialized once at startup.
unsafe impl Sync for WlInterface {}

#[repr(C)]
#[derive(Clone, Copy)]
union WlArgument {
    i: i32,
    u: u32,
    s: *const c_char,
    o: *mut c_void,
    h: i32,
}

struct WaylandClient {
    _lib: Library,
    wl_registry_interface: *const WlInterface,
    wl_buffer_interface: *const WlInterface,
    wl_callback_interface: *const WlInterface,
    rosetta_interface: Box<WlInterface>,
    _rosetta_methods: Box<[WlMessage; 3]>,
    _rosetta_types: Box<[*const WlInterface; 7]>,
    display_create_queue: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    event_queue_destroy: unsafe extern "C" fn(*mut c_void),
    display_roundtrip_queue: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    display_dispatch_queue_pending: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    display_dispatch_queue: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    display_flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    proxy_create_wrapper: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    proxy_wrapper_destroy: unsafe extern "C" fn(*mut c_void),
    proxy_set_queue: unsafe extern "C" fn(*mut c_void, *mut c_void),
    proxy_destroy: unsafe extern "C" fn(*mut c_void),
    proxy_get_version: unsafe extern "C" fn(*mut c_void) -> u32,
    proxy_add_listener:
        unsafe extern "C" fn(*mut c_void, *const *const c_void, *mut c_void) -> c_int,
    proxy_marshal_array: unsafe extern "C" fn(*mut c_void, u32, *mut WlArgument),
    proxy_marshal_array_constructor_versioned: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *mut WlArgument,
        *const WlInterface,
        u32,
    ) -> *mut c_void,
}

// SAFETY: WaylandClient holds immutable function pointers and static protocol descriptors
// backed by the retained libwayland-client.so.0 DSO.
unsafe impl Send for WaylandClient {}
// SAFETY: all fields are immutable after initialization in OnceLock.
unsafe impl Sync for WaylandClient {}

impl WaylandClient {
    fn get() -> Result<&'static Self> {
        static CLIENT: OnceLock<std::result::Result<WaylandClient, String>> = OnceLock::new();
        CLIENT
            .get_or_init(Self::load)
            .as_ref()
            .map_err(|err| err.clone().into())
    }

    fn load() -> std::result::Result<Self, String> {
        // SAFETY: libwayland-client.so.0 is already loaded by any Wayland application.
        let lib = unsafe { Library::new("libwayland-client.so.0") }
            .map_err(|e| format!("libwayland-client.so.0: {e}"))?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                // SAFETY: symbol names and signatures match the frozen libwayland-client C ABI.
                unsafe { *lib.get::<$ty>($name).map_err(|e| e.to_string())? }
            }};
        }
        macro_rules! iface {
            ($name:literal) => {{
                // SAFETY: exported wl_interface globals live for the lifetime of libwayland-client.
                unsafe {
                    lib.get::<*const WlInterface>($name)
                        .map_err(|e| e.to_string())?
                        .into_raw()
                        .as_raw_ptr() as *const WlInterface
                }
            }};
        }
        let wl_registry_interface = iface!(b"wl_registry_interface\0");
        let wl_buffer_interface = iface!(b"wl_buffer_interface\0");
        let wl_callback_interface = iface!(b"wl_callback_interface\0");

        let types = Box::new([
            // create_buffer("nuiiu"): 5 arguments
            wl_buffer_interface,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            // set_acquire_fence("oh"): 2 arguments
            wl_buffer_interface,
            ptr::null(),
        ]);
        // SAFETY: index 5 points to the 2-element slice for set_acquire_fence inside types[0..7].
        let fence_types = unsafe { types.as_ptr().add(5) };
        let methods = Box::new([
            WlMessage {
                name: c"destroy".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null(),
            },
            WlMessage {
                name: c"create_buffer".as_ptr(),
                signature: c"nuiiu".as_ptr(),
                types: types.as_ptr(),
            },
            WlMessage {
                name: c"set_acquire_fence".as_ptr(),
                signature: c"oh".as_ptr(),
                types: fence_types,
            },
        ]);
        let rosetta_interface = Box::new(WlInterface {
            name: c"zwp_rosetta_gfxstream_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: methods.as_ptr(),
            event_count: 0,
            events: ptr::null(),
        });

        Ok(Self {
            wl_registry_interface,
            wl_buffer_interface,
            wl_callback_interface,
            rosetta_interface,
            _rosetta_methods: methods,
            _rosetta_types: types,
            display_create_queue: sym!(b"wl_display_create_queue\0", _),
            event_queue_destroy: sym!(b"wl_event_queue_destroy\0", _),
            display_roundtrip_queue: sym!(b"wl_display_roundtrip_queue\0", _),
            display_dispatch_queue_pending: sym!(b"wl_display_dispatch_queue_pending\0", _),
            display_dispatch_queue: sym!(b"wl_display_dispatch_queue\0", _),
            display_flush: sym!(b"wl_display_flush\0", _),
            proxy_create_wrapper: sym!(b"wl_proxy_create_wrapper\0", _),
            proxy_wrapper_destroy: sym!(b"wl_proxy_wrapper_destroy\0", _),
            proxy_set_queue: sym!(b"wl_proxy_set_queue\0", _),
            proxy_destroy: sym!(b"wl_proxy_destroy\0", _),
            proxy_get_version: sym!(b"wl_proxy_get_version\0", _),
            proxy_add_listener: sym!(b"wl_proxy_add_listener\0", _),
            proxy_marshal_array: sym!(b"wl_proxy_marshal_array\0", _),
            proxy_marshal_array_constructor_versioned: sym!(
                b"wl_proxy_marshal_array_constructor_versioned\0",
                _
            ),
            _lib: lib,
        })
    }
}

struct RegistryBind {
    client: &'static WaylandClient,
    gfxstream: *mut c_void,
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
    if iface != c"zwp_rosetta_gfxstream_v1" {
        return;
    }
    // SAFETY: data points to RegistryBind live on the stack for the duration of roundtrip_queue.
    let state = unsafe { &mut *data.cast::<RegistryBind>() };
    if !state.gfxstream.is_null() {
        return;
    }
    let bind_version = version.min(1);
    let mut args = [
        WlArgument { u: name },
        WlArgument { s: interface },
        WlArgument { u: bind_version },
        WlArgument { o: ptr::null_mut() },
    ];
    // SAFETY: wl_registry::bind is opcode 0 with signature "usun".
    state.gfxstream = unsafe {
        (state.client.proxy_marshal_array_constructor_versioned)(
            registry,
            0,
            args.as_mut_ptr(),
            &*state.client.rosetta_interface,
            bind_version,
        )
    };
}

unsafe extern "C" fn registry_global_remove(
    _data: *mut c_void,
    _registry: *mut c_void,
    _name: u32,
) {
}

#[repr(transparent)]
struct Listener<const N: usize>([*const c_void; N]);

// SAFETY: Listener tables contain only immutable function pointers to `extern "C"` callbacks.
unsafe impl<const N: usize> Sync for Listener<N> {}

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
    wl_buffer: *mut c_void,
    busy: Arc<AtomicBool>,
}

pub(super) struct Display {
    client: &'static WaylandClient,
    wl_display: *mut c_void,
    queue: *mut c_void,
    display_wrapper: *mut c_void,
    surface_wrapper: *mut c_void,
    surface_version: u32,
    registry: *mut c_void,
    gfxstream: *mut c_void,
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
            gfxstream: ptr::null_mut(),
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
            gfxstream: ptr::null_mut(),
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
        self.gfxstream = bind.gfxstream;
        if roundtrip < 0 || self.gfxstream.is_null() {
            return Err("Wayland compositor does not advertise zwp_rosetta_gfxstream_v1".into());
        }
        Ok(())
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
        let busy = Arc::new(AtomicBool::new(false));
        let mut args = [
            WlArgument { o: ptr::null_mut() },
            WlArgument {
                u: buffer.color_buffer_id(),
            },
            WlArgument {
                i: i32::from(size.0),
            },
            WlArgument {
                i: i32::from(size.1),
            },
            WlArgument {
                u: buffer.drm_format(),
            },
        ];
        // SAFETY: zwp_rosetta_gfxstream_v1::create_buffer is opcode 1 ("nuiiu").
        let wl_buffer = unsafe {
            (self.client.proxy_marshal_array_constructor_versioned)(
                self.gfxstream,
                1,
                args.as_mut_ptr(),
                self.client.wl_buffer_interface,
                1,
            )
        };
        if wl_buffer.is_null() {
            return Err("zwp_rosetta_gfxstream_v1::create_buffer failed".into());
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
            wl_buffer,
            busy,
        })
    }

    pub fn release(&self, slot: &Slot) -> Result<()> {
        // SAFETY: wl_buffer::destroy is opcode 0 on a live wl_buffer proxy.
        unsafe {
            (self.client.proxy_marshal_array)(slot.wl_buffer, 0, ptr::null_mut());
            (self.client.proxy_destroy)(slot.wl_buffer);
        }
        Ok(())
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
        loop {
            if let Some(i) = slots
                .iter()
                .enumerate()
                .position(|(i, s)| i != current && !s.busy.load(Ordering::Acquire))
            {
                return Ok(i);
            }
            if slots.len() < 3 {
                return Ok(slots.len());
            }
            self.dispatch_blocking()?;
        }
    }

    pub fn submit(&mut self, slot: &mut Slot, fence: Option<OwnedFd>) -> Result<()> {
        if let Some(fence) = fence {
            let mut args = [
                WlArgument { o: slot.wl_buffer },
                WlArgument {
                    h: fence.as_raw_fd(),
                },
            ];
            // SAFETY: zwp_rosetta_gfxstream_v1::set_acquire_fence is opcode 2 ("oh");
            // libwayland dups the FD before returning so OwnedFd drops cleanly afterward.
            unsafe {
                (self.client.proxy_marshal_array)(self.gfxstream, 2, args.as_mut_ptr());
            }
        }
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
        let mut damage_args = [
            WlArgument { i: 0 },
            WlArgument { i: 0 },
            WlArgument { i: i32::MAX },
            WlArgument { i: i32::MAX },
        ];
        // wl_surface::damage_buffer (opcode 9) requires wl_surface v4+; fallback to damage (opcode 2).
        let damage_opcode = if self.surface_version >= 4 { 9 } else { 2 };
        // SAFETY: both damage opcodes take four i32 arguments ("iiii").
        unsafe {
            (self.client.proxy_marshal_array)(
                self.surface_wrapper,
                damage_opcode,
                damage_args.as_mut_ptr(),
            );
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
        // SAFETY: destroy all non-null proxies bound to our private queue before the queue itself.
        unsafe {
            let cb = self.frame_cb.swap(ptr::null_mut(), Ordering::AcqRel);
            if !cb.is_null() {
                (self.client.proxy_destroy)(cb);
            }
            if !self.gfxstream.is_null() {
                (self.client.proxy_marshal_array)(self.gfxstream, 0, ptr::null_mut());
                (self.client.proxy_destroy)(self.gfxstream);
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
