//! Dynamic `libwayland-client.so.0` loader and frozen wire protocol descriptors for
//! `zwp_linux_dmabuf_v1` and `wp_linux_drm_syncobj_v1`.
use libloading::Library;
use std::{
    error::Error,
    ffi::{c_char, c_int, c_void},
    ptr,
    sync::OnceLock,
};

pub(super) const WL_EGL_WINDOW_VERSION: isize = 3;
pub(super) const DMA_BUF_SYNC_WRITE: u32 = 2;
// _IOW('b', 3, struct dma_buf_import_sync_file) on Linux aarch64/x86_64.
pub(super) const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::c_ulong = 0x4008_6203;

#[repr(C)]
pub(super) struct DmaBufImportSyncFile {
    pub flags: u32,
    pub fd: i32,
}

/// Frozen Wayland `wayland-egl-backend.h` ABI (`WL_EGL_WINDOW_VERSION == 3`).
#[repr(C)]
pub(super) struct WlEglWindow {
    pub version: isize,
    pub width: c_int,
    pub height: c_int,
    pub dx: c_int,
    pub dy: c_int,
    pub attached_width: c_int,
    pub attached_height: c_int,
    pub driver_private: *mut c_void,
    pub resize_callback: Option<unsafe extern "C" fn(*mut WlEglWindow, *mut c_void)>,
    pub destroy_window_callback: Option<unsafe extern "C" fn(*mut c_void)>,
    pub surface: *mut c_void,
}

#[repr(C)]
pub(super) struct WlMessage {
    pub name: *const c_char,
    pub signature: *const c_char,
    pub types: *const *const WlInterface,
}

#[repr(C)]
pub(super) struct WlInterface {
    pub name: *const c_char,
    pub version: c_int,
    pub method_count: c_int,
    pub methods: *const WlMessage,
    pub event_count: c_int,
    pub events: *const WlMessage,
}

// SAFETY: WlInterface describes immutable protocol metadata initialized once at startup.
unsafe impl Sync for WlInterface {}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) union WlArgument {
    pub i: i32,
    pub u: u32,
    pub s: *const c_char,
    pub o: *mut c_void,
    pub h: i32,
}

#[repr(transparent)]
pub(super) struct Listener<const N: usize>(pub [*const c_void; N]);

// SAFETY: Listener tables contain only immutable function pointers to `extern "C"` callbacks.
unsafe impl<const N: usize> Sync for Listener<N> {}

pub(super) struct WaylandClient {
    _lib: Library,
    pub wl_registry_interface: *const WlInterface,
    pub wl_buffer_interface: *const WlInterface,
    pub wl_callback_interface: *const WlInterface,
    pub dmabuf_interface: Box<WlInterface>,
    pub params_interface: Box<WlInterface>,
    pub syncobj_manager_interface: Box<WlInterface>,
    pub syncobj_surface_interface: Box<WlInterface>,
    pub syncobj_timeline_interface: Box<WlInterface>,
    _dmabuf_methods: Box<[WlMessage; 2]>,
    _dmabuf_events: Box<[WlMessage; 2]>,
    _dmabuf_types: Box<[*const WlInterface; 4]>,
    _params_methods: Box<[WlMessage; 4]>,
    _params_events: Box<[WlMessage; 2]>,
    _params_types: Box<[*const WlInterface; 12]>,
    _syncobj_timeline_methods: Box<[WlMessage; 1]>,
    _syncobj_surface_methods: Box<[WlMessage; 3]>,
    _syncobj_surface_types: Box<[*const WlInterface; 3]>,
    _syncobj_manager_methods: Box<[WlMessage; 3]>,
    _syncobj_manager_types: Box<[*const WlInterface; 4]>,
    pub display_create_queue: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub event_queue_destroy: unsafe extern "C" fn(*mut c_void),
    pub display_roundtrip_queue: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub display_dispatch_queue_pending: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub display_dispatch_queue: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub display_flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub proxy_create_wrapper: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub proxy_wrapper_destroy: unsafe extern "C" fn(*mut c_void),
    pub proxy_set_queue: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub proxy_destroy: unsafe extern "C" fn(*mut c_void),
    pub proxy_get_version: unsafe extern "C" fn(*mut c_void) -> u32,
    pub proxy_add_listener:
        unsafe extern "C" fn(*mut c_void, *const *const c_void, *mut c_void) -> c_int,
    pub proxy_marshal_array: unsafe extern "C" fn(*mut c_void, u32, *mut WlArgument),
    pub proxy_marshal_array_constructor_versioned: unsafe extern "C" fn(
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
    pub fn get() -> std::result::Result<&'static Self, Box<dyn Error>> {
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
        let wl_surface_interface = iface!(b"wl_surface_interface\0");
        let wl_buffer_interface = iface!(b"wl_buffer_interface\0");
        let wl_callback_interface = iface!(b"wl_callback_interface\0");

        let params_types = Box::new([
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            wl_buffer_interface,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            wl_buffer_interface,
        ]);
        // SAFETY: offsets 6 and 11 lie within params_types[0..12] pinned inside Self.
        let (create_immed_types, created_types) =
            unsafe { (params_types.as_ptr().add(6), params_types.as_ptr().add(11)) };
        let params_methods = Box::new([
            WlMessage {
                name: c"destroy".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null(),
            },
            WlMessage {
                name: c"add".as_ptr(),
                signature: c"huuuuu".as_ptr(),
                types: params_types.as_ptr(),
            },
            WlMessage {
                name: c"create".as_ptr(),
                signature: c"iiuu".as_ptr(),
                types: params_types.as_ptr(),
            },
            WlMessage {
                name: c"create_immed".as_ptr(),
                signature: c"2niiuu".as_ptr(),
                types: create_immed_types,
            },
        ]);
        let params_events = Box::new([
            WlMessage {
                name: c"created".as_ptr(),
                signature: c"n".as_ptr(),
                types: created_types,
            },
            WlMessage {
                name: c"failed".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null(),
            },
        ]);
        let params_interface = Box::new(WlInterface {
            name: c"zwp_linux_buffer_params_v1".as_ptr(),
            version: 4,
            method_count: 4,
            methods: params_methods.as_ptr(),
            event_count: 2,
            events: params_events.as_ptr(),
        });

        let dmabuf_types = Box::new([
            &*params_interface as *const WlInterface,
            ptr::null(),
            ptr::null(),
            ptr::null(),
        ]);
        // SAFETY: offset 1 lies within dmabuf_types[0..4] pinned inside Self.
        let dmabuf_event_types = unsafe { dmabuf_types.as_ptr().add(1) };
        let dmabuf_methods = Box::new([
            WlMessage {
                name: c"destroy".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null(),
            },
            WlMessage {
                name: c"create_params".as_ptr(),
                signature: c"n".as_ptr(),
                types: dmabuf_types.as_ptr(),
            },
        ]);
        let dmabuf_events = Box::new([
            WlMessage {
                name: c"format".as_ptr(),
                signature: c"u".as_ptr(),
                types: dmabuf_event_types,
            },
            WlMessage {
                name: c"modifier".as_ptr(),
                signature: c"3uuu".as_ptr(),
                types: dmabuf_event_types,
            },
        ]);
        let dmabuf_interface = Box::new(WlInterface {
            name: c"zwp_linux_dmabuf_v1".as_ptr(),
            version: 3,
            method_count: 2,
            methods: dmabuf_methods.as_ptr(),
            event_count: 2,
            events: dmabuf_events.as_ptr(),
        });

        let syncobj_timeline_methods = Box::new([WlMessage {
            name: c"destroy".as_ptr(),
            signature: c"".as_ptr(),
            types: ptr::null(),
        }]);
        let syncobj_timeline_interface = Box::new(WlInterface {
            name: c"wp_linux_drm_syncobj_timeline_v1".as_ptr(),
            version: 1,
            method_count: 1,
            methods: syncobj_timeline_methods.as_ptr(),
            event_count: 0,
            events: ptr::null(),
        });

        let syncobj_surface_types = Box::new([
            &*syncobj_timeline_interface as *const WlInterface,
            ptr::null(),
            ptr::null(),
        ]);
        let syncobj_surface_methods = Box::new([
            WlMessage {
                name: c"destroy".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null(),
            },
            WlMessage {
                name: c"set_acquire_point".as_ptr(),
                signature: c"ouu".as_ptr(),
                types: syncobj_surface_types.as_ptr(),
            },
            WlMessage {
                name: c"set_release_point".as_ptr(),
                signature: c"ouu".as_ptr(),
                types: syncobj_surface_types.as_ptr(),
            },
        ]);
        let syncobj_surface_interface = Box::new(WlInterface {
            name: c"wp_linux_drm_syncobj_surface_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: syncobj_surface_methods.as_ptr(),
            event_count: 0,
            events: ptr::null(),
        });

        let syncobj_manager_types = Box::new([
            &*syncobj_surface_interface as *const WlInterface,
            wl_surface_interface,
            &*syncobj_timeline_interface as *const WlInterface,
            ptr::null(),
        ]);
        // SAFETY: offset 2 lies within syncobj_manager_types[0..4] pinned inside Self.
        let import_timeline_types = unsafe { syncobj_manager_types.as_ptr().add(2) };
        let syncobj_manager_methods = Box::new([
            WlMessage {
                name: c"destroy".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null(),
            },
            WlMessage {
                name: c"get_surface".as_ptr(),
                signature: c"no".as_ptr(),
                types: syncobj_manager_types.as_ptr(),
            },
            WlMessage {
                name: c"import_timeline".as_ptr(),
                signature: c"nh".as_ptr(),
                types: import_timeline_types,
            },
        ]);
        let syncobj_manager_interface = Box::new(WlInterface {
            name: c"wp_linux_drm_syncobj_manager_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: syncobj_manager_methods.as_ptr(),
            event_count: 0,
            events: ptr::null(),
        });

        Ok(Self {
            wl_registry_interface,
            wl_buffer_interface,
            wl_callback_interface,
            dmabuf_interface,
            params_interface,
            syncobj_manager_interface,
            syncobj_surface_interface,
            syncobj_timeline_interface,
            _dmabuf_methods: dmabuf_methods,
            _dmabuf_events: dmabuf_events,
            _dmabuf_types: dmabuf_types,
            _params_methods: params_methods,
            _params_events: params_events,
            _params_types: params_types,
            _syncobj_timeline_methods: syncobj_timeline_methods,
            _syncobj_surface_methods: syncobj_surface_methods,
            _syncobj_surface_types: syncobj_surface_types,
            _syncobj_manager_methods: syncobj_manager_methods,
            _syncobj_manager_types: syncobj_manager_types,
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
