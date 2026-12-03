//! Server implementation of the `zwp_rosetta_gfxstream_v1` zero-copy Wayland buffer protocol.

use crate::{
    control::close_if_valid,
    sys::{
        SyncStatic, WL_DISPLAY_ERROR_INVALID_OBJECT, container_of, wl_buffer_interface,
        wl_buffer_send_release, wl_client, wl_client_post_no_memory, wl_display,
        wl_display_add_destroy_listener, wl_global, wl_global_create, wl_global_destroy,
        wl_interface, wl_list_remove, wl_listener, wl_message, wl_resource, wl_resource_create,
        wl_resource_destroy, wl_resource_get_user_data, wl_resource_instance_of,
        wl_resource_post_error, wl_resource_set_implementation, wl_signal_add, wlr_buffer,
        wlr_buffer_drop, wlr_buffer_impl, wlr_buffer_init, wlr_buffer_register_resource_interface,
        wlr_buffer_resource_interface,
    },
};
use std::{
    ffi::{c_int, c_void},
    mem,
    os::fd::RawFd,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[repr(C)]
pub(crate) struct RosettaGfxstreamBuffer {
    pub(crate) base: wlr_buffer,
    resource: *mut wl_resource,
    release: wl_listener,
    pub(crate) cb_handle: u32,
    pub(crate) drm_format: u32,
    acquire_fence_fd: RawFd,
}

#[repr(C)]
struct WlBufferImpl {
    destroy: Option<unsafe extern "C" fn(*mut wl_client, *mut wl_resource)>,
}

#[repr(C)]
struct ZwpRosettaGfxstreamImpl {
    destroy: Option<unsafe extern "C" fn(*mut wl_client, *mut wl_resource)>,
    create_buffer:
        Option<unsafe extern "C" fn(*mut wl_client, *mut wl_resource, u32, u32, i32, i32, u32)>,
    set_acquire_fence:
        Option<unsafe extern "C" fn(*mut wl_client, *mut wl_resource, *mut wl_resource, i32)>,
}

#[repr(C)]
struct GfxstreamGlobalState {
    global: *mut wl_global,
    display_destroy: wl_listener,
}

struct GfxstreamProtoDesc {
    interface: Box<wl_interface>,
    _methods: Box<[wl_message; 3]>,
    _types: Box<[*const wl_interface; 7]>,
}

// SAFETY: `GfxstreamProtoDesc` holds immutable Wayland interface metadata initialized once.
unsafe impl Send for GfxstreamProtoDesc {}
// SAFETY: `GfxstreamProtoDesc` is read-only after initialization in `OnceLock`.
unsafe impl Sync for GfxstreamProtoDesc {}

fn protocol_interface() -> &'static wl_interface {
    static PROTO: OnceLock<GfxstreamProtoDesc> = OnceLock::new();
    let desc = PROTO.get_or_init(|| {
        let buffer_iface: *const wl_interface = &raw const wl_buffer_interface;
        let types = Box::new([
            buffer_iface,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            buffer_iface,
            ptr::null(),
        ]);
        // SAFETY: index 5 points into the 7-element `types` array for `set_acquire_fence("oh")`.
        let fence_types = unsafe { types.as_ptr().add(5) };
        let methods = Box::new([
            wl_message {
                name: c"destroy".as_ptr(),
                signature: c"".as_ptr(),
                types: ptr::null_mut(),
            },
            wl_message {
                name: c"create_buffer".as_ptr(),
                signature: c"nuiiu".as_ptr(),
                types: types.as_ptr().cast_mut(),
            },
            wl_message {
                name: c"set_acquire_fence".as_ptr(),
                signature: c"oh".as_ptr(),
                types: fence_types.cast_mut(),
            },
        ]);
        let interface = Box::new(wl_interface {
            name: c"zwp_rosetta_gfxstream_v1".as_ptr(),
            version: 1,
            method_count: 3,
            methods: methods.as_ptr(),
            event_count: 0,
            events: ptr::null(),
        });
        GfxstreamProtoDesc {
            interface,
            _methods: methods,
            _types: types,
        }
    });
    &desc.interface
}

static GFXSTREAM_BUFFER_IMPL: wlr_buffer_impl = wlr_buffer_impl {
    destroy: Some(gfxstream_buffer_destroy),
    get_dmabuf: None,
    get_shm: None,
    begin_data_ptr_access: None,
    end_data_ptr_access: None,
};

static WL_BUFFER_IMPL: WlBufferImpl = WlBufferImpl {
    destroy: Some(wl_buffer_handle_destroy),
};

static GFXSTREAM_RESOURCE_IFACE: SyncStatic<wlr_buffer_resource_interface> =
    SyncStatic(wlr_buffer_resource_interface {
        name: c"rosetta_gfxstream_buffer".as_ptr(),
        is_instance: Some(gfxstream_resource_is_instance),
        from_resource: Some(gfxstream_resource_from_resource),
    });

static GFXSTREAM_PROTO_IMPL: ZwpRosettaGfxstreamImpl = ZwpRosettaGfxstreamImpl {
    destroy: Some(handle_proto_destroy),
    create_buffer: Some(handle_proto_create_buffer),
    set_acquire_fence: Some(handle_proto_set_acquire_fence),
};

/// Returns the underlying `RosettaGfxstreamBuffer` if `buffer` was created by this protocol.
///
/// # Safety
/// `buffer` must be null or a valid `wlr_buffer` pointer.
pub(crate) unsafe fn buffer_from_wlr(buffer: *mut wlr_buffer) -> *mut RosettaGfxstreamBuffer {
    if buffer.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `buffer` is valid; comparing `impl_` identifies our subtype.
    unsafe {
        if (*buffer).impl_ != &raw const GFXSTREAM_BUFFER_IMPL {
            return ptr::null_mut();
        }
        container_of!(buffer, RosettaGfxstreamBuffer, base)
    }
}

/// Waits up to 100 ms for the optional eventfd acquire fence attached to `buf`, then closes it.
pub(crate) fn wait_buffer_fence(buf: &mut RosettaGfxstreamBuffer) {
    let fd = buf.acquire_fence_fd;
    if fd < 0 {
        return;
    }
    buf.acquire_fence_fd = -1;
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = loop {
        // SAFETY: `pfd` points to a single valid `pollfd` with an open descriptor.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, 100) };
        if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break rc;
    };
    if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
        let mut val = 0u64;
        // SAFETY: draining the 8-byte eventfd counter into `val`.
        let _ = unsafe { libc::read(fd, (&raw mut val).cast(), mem::size_of::<u64>()) };
    }
    close_if_valid(fd);
}

/// Publishes the `zwp_rosetta_gfxstream_v1` global on `display`.
///
/// # Safety
/// `display` must be a valid `wl_display`.
pub(crate) unsafe fn global_create(display: *mut wl_display) -> bool {
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if !REGISTERED.swap(true, Ordering::AcqRel) {
        // SAFETY: `GFXSTREAM_RESOURCE_IFACE` has `'static` lifetime.
        unsafe {
            wlr_buffer_register_resource_interface(&raw const GFXSTREAM_RESOURCE_IFACE.0);
        }
    }

    // SAFETY: zero-initialized `wl_listener` is populated before registration.
    let mut state = Box::new(GfxstreamGlobalState {
        global: ptr::null_mut(),
        display_destroy: unsafe { mem::zeroed() },
    });
    // SAFETY: `display` is valid and `protocol_interface()` is `'static`.
    let global = unsafe {
        wl_global_create(
            display,
            protocol_interface(),
            1,
            ptr::null_mut(),
            Some(bind_gfxstream_global),
        )
    };
    if global.is_null() {
        return false;
    }
    state.global = global;
    state.display_destroy.notify = Some(handle_display_destroy);
    let raw = Box::into_raw(state);
    // SAFETY: `raw` remains pinned until `handle_display_destroy` frees it.
    unsafe {
        wl_display_add_destroy_listener(display, &raw mut (*raw).display_destroy);
    }
    true
}

unsafe extern "C" fn gfxstream_buffer_destroy(wlr_buf: *mut wlr_buffer) {
    // SAFETY: `wlr_buf` is embedded inside a `Box<RosettaGfxstreamBuffer>`.
    unsafe {
        let raw = container_of!(wlr_buf, RosettaGfxstreamBuffer, base);
        wl_list_remove(&raw mut (*raw).release.link);
        close_if_valid((*raw).acquire_fence_fd);
        (*raw).acquire_fence_fd = -1;
        drop(Box::from_raw(raw));
    }
}

unsafe extern "C" fn handle_buffer_release(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is the `release` field of a live `RosettaGfxstreamBuffer`.
    unsafe {
        let buf = container_of!(listener, RosettaGfxstreamBuffer, release);
        if !(*buf).resource.is_null() {
            wl_buffer_send_release((*buf).resource);
        }
    }
}

unsafe extern "C" fn wl_buffer_handle_destroy(_client: *mut wl_client, resource: *mut wl_resource) {
    // SAFETY: standard Wayland destructor request.
    unsafe {
        wl_resource_destroy(resource);
    }
}

unsafe extern "C" fn wl_buffer_handle_resource_destroy(resource: *mut wl_resource) {
    // SAFETY: `resource` holds our `RosettaGfxstreamBuffer` user data pointer.
    unsafe {
        let buf = wl_resource_get_user_data(resource).cast::<RosettaGfxstreamBuffer>();
        if buf.is_null() {
            return;
        }
        (*buf).resource = ptr::null_mut();
        wlr_buffer_drop(&raw mut (*buf).base);
    }
}

unsafe extern "C" fn gfxstream_resource_is_instance(resource: *mut wl_resource) -> bool {
    // SAFETY: `wl_buffer_interface` and `WL_BUFFER_IMPL` are `'static`.
    unsafe {
        wl_resource_instance_of(
            resource,
            &raw const wl_buffer_interface,
            (&raw const WL_BUFFER_IMPL).cast(),
        ) != 0
    }
}

unsafe extern "C" fn gfxstream_resource_from_resource(
    resource: *mut wl_resource,
) -> *mut wlr_buffer {
    // SAFETY: caller verified `is_instance` before calling `from_resource`.
    unsafe {
        let buf = wl_resource_get_user_data(resource).cast::<RosettaGfxstreamBuffer>();
        if buf.is_null() {
            ptr::null_mut()
        } else {
            &raw mut (*buf).base
        }
    }
}

unsafe extern "C" fn handle_proto_destroy(_client: *mut wl_client, resource: *mut wl_resource) {
    // SAFETY: standard Wayland destructor request.
    unsafe {
        wl_resource_destroy(resource);
    }
}

unsafe extern "C" fn handle_proto_create_buffer(
    client: *mut wl_client,
    resource: *mut wl_resource,
    id: u32,
    color_buffer_id: u32,
    width: i32,
    height: i32,
    format: u32,
) {
    if color_buffer_id == 0 || width <= 0 || height <= 0 {
        // SAFETY: posting a protocol error with a valid format string and arguments.
        unsafe {
            wl_resource_post_error(
                resource,
                WL_DISPLAY_ERROR_INVALID_OBJECT,
                c"invalid gfxstream buffer %u (%dx%d)".as_ptr(),
                color_buffer_id,
                width,
                height,
            );
        }
        return;
    }

    // SAFETY: zero-initialized `wlr_buffer` and `wl_listener` are initialized immediately below.
    let buf = Box::new(RosettaGfxstreamBuffer {
        base: unsafe { mem::zeroed() },
        resource: ptr::null_mut(),
        release: unsafe { mem::zeroed() },
        cb_handle: color_buffer_id,
        drm_format: format,
        acquire_fence_fd: -1,
    });
    let raw = Box::into_raw(buf);

    // SAFETY: `raw` is heap-pinned and owned by wlroots (`wlr_buffer_drop` triggers destroy).
    unsafe {
        wlr_buffer_init(
            &raw mut (*raw).base,
            &raw const GFXSTREAM_BUFFER_IMPL,
            width,
            height,
        );
        (*raw).release.notify = Some(handle_buffer_release);
        wl_signal_add(&raw mut (*raw).base.events.release, &raw mut (*raw).release);

        let res = wl_resource_create(client, &raw const wl_buffer_interface, 1, id);
        if res.is_null() {
            wlr_buffer_drop(&raw mut (*raw).base);
            wl_client_post_no_memory(client);
            return;
        }
        (*raw).resource = res;
        wl_resource_set_implementation(
            res,
            (&raw const WL_BUFFER_IMPL).cast(),
            raw.cast(),
            Some(wl_buffer_handle_resource_destroy),
        );
    }
}

unsafe extern "C" fn handle_proto_set_acquire_fence(
    _client: *mut wl_client,
    resource: *mut wl_resource,
    buffer_resource: *mut wl_resource,
    fence_fd: i32,
) {
    // SAFETY: validating that `buffer_resource` belongs to our `wl_buffer` implementation.
    let is_ours = unsafe { gfxstream_resource_is_instance(buffer_resource) };
    if !is_ours {
        close_if_valid(fence_fd);
        // SAFETY: posting protocol error on the valid `resource`.
        unsafe {
            wl_resource_post_error(
                resource,
                WL_DISPLAY_ERROR_INVALID_OBJECT,
                c"buffer is not a zwp_rosetta_gfxstream_v1 buffer".as_ptr(),
            );
        }
        return;
    }
    // SAFETY: `buffer_resource` is guaranteed to hold a `RosettaGfxstreamBuffer` user data pointer.
    let buf =
        unsafe { wl_resource_get_user_data(buffer_resource).cast::<RosettaGfxstreamBuffer>() };
    if buf.is_null() {
        close_if_valid(fence_fd);
        return;
    }
    // SAFETY: `buf` is valid and owned on the Wayland event loop thread.
    unsafe {
        close_if_valid((*buf).acquire_fence_fd);
        (*buf).acquire_fence_fd = fence_fd;
    }
}

unsafe extern "C" fn bind_gfxstream_global(
    client: *mut wl_client,
    _data: *mut c_void,
    version: u32,
    id: u32,
) {
    // SAFETY: binding a client resource to our `'static` protocol interface and implementation.
    unsafe {
        let res = wl_resource_create(client, protocol_interface(), version as c_int, id);
        if res.is_null() {
            wl_client_post_no_memory(client);
            return;
        }
        wl_resource_set_implementation(
            res,
            (&raw const GFXSTREAM_PROTO_IMPL).cast(),
            ptr::null_mut(),
            None,
        );
    }
}

unsafe extern "C" fn handle_display_destroy(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is embedded in a `Box<GfxstreamGlobalState>` created in `global_create`.
    unsafe {
        let raw = container_of!(listener, GfxstreamGlobalState, display_destroy);
        wl_list_remove(&raw mut (*raw).display_destroy.link);
        wl_global_destroy((*raw).global);
        drop(Box::from_raw(raw));
    }
}
