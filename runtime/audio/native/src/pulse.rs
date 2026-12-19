mod limits;
mod sink;
mod sink_handles;
mod source;
mod source_handles;

use crate::{
    AudioCallbacks,
    activity::{ActivitySender, CaptureAuth, FocusState, ServerActivity},
    wake::WakeEvent,
};
use asl_pulseaudio::sys as ffi;
use ffi::*;
use sink::Sink;
use sink_handles::{HookSlot, Pinned};
use source::Source;
use std::{
    ffi::{CStr, c_void},
    io,
    ptr::NonNull,
    sync::{Arc, OnceLock},
};

struct Mainloop(NonNull<pa_threaded_mainloop>);

impl Mainloop {
    fn new() -> Result<Self, i32> {
        // SAFETY: `pa_threaded_mainloop_new` takes no arguments and returns a newly allocated
        // mainloop or null on failure.
        let ptr = unsafe { NonNull::new(pa_threaded_mainloop_new()) }.ok_or(libc::ENOMEM)?;
        // SAFETY: `ptr` is uniquely owned before the mainloop thread starts.
        unsafe {
            pa_threaded_mainloop_set_name(ptr.as_ptr(), c"asl-pa".as_ptr());
        }
        Ok(Self(ptr))
    }

    fn as_ptr(&self) -> *mut pa_threaded_mainloop {
        self.0.as_ptr()
    }

    fn api(&self) -> Result<NonNull<pa_mainloop_api>, i32> {
        // SAFETY: `self.0` is live; the returned API table is owned by the mainloop.
        unsafe { NonNull::new(pa_threaded_mainloop_get_api(self.0.as_ptr())) }.ok_or(libc::EIO)
    }
}

impl Drop for Mainloop {
    fn drop(&mut self) {
        // SAFETY: `Server::drop` stops the mainloop thread and drops all core/protocol/sink
        // handles before `Mainloop` drops.
        unsafe {
            pa_threaded_mainloop_free(self.0.as_ptr());
        }
    }
}

struct Core(NonNull<pa_core>);

impl Core {
    /// # Safety
    /// `api` must be owned by a `Mainloop` that outlives `Core`.
    unsafe fn new(api: NonNull<pa_mainloop_api>) -> Result<Self, i32> {
        // SAFETY: Caller guarantees `api` outlives `Core`; setup runs exclusively before the
        // mainloop starts.
        let core = unsafe { NonNull::new(pa_core_new(api.as_ptr(), true, true, 4 * 1024 * 1024)) }
            .ok_or(libc::ENOMEM)?;
        // The CPU mixer function tables and the first memblock pool allocation
        // initialize process-wide state. Publish both before any sink thread runs.
        static CPU: OnceLock<pa_cpu_info> = OnceLock::new();
        let cpu = CPU.get_or_init(|| {
            // SAFETY: `pa_cpu_init` fills a zero-initialized `pa_cpu_info`; `core.mempool` is
            // initialized by `pa_core_new`.
            unsafe {
                let mut info = std::mem::zeroed();
                pa_cpu_init(&mut info);
                if let Some(warm) = NonNull::new(pa_memblock_new_pool((*core.as_ptr()).mempool, 8))
                {
                    pa_memblock_unref(warm.as_ptr());
                }
                info
            }
        });
        // SAFETY: `core` is uniquely owned before the mainloop starts.
        unsafe {
            let raw = core.as_ptr();
            (*raw).cpu_info = *cpu;
            (*raw).set_disallow_module_loading(true);
            (*raw).set_disallow_exit(true);
            (*raw).set_flat_volumes(false);
            limits::install(core);
        }
        Ok(Self(core))
    }

    fn ptr(&self) -> NonNull<pa_core> {
        self.0
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        // SAFETY: The mainloop thread is stopped and listener/protocol/sink have already been
        // dropped before `Core` drops.
        unsafe {
            pa_scache_free_all(self.0.as_ptr());
            pa_object_unref(self.0.as_ptr().cast());
        }
    }
}

struct NativeProtocol(NonNull<pa_native_protocol>);

impl NativeProtocol {
    fn get(core: &Core) -> Result<Self, i32> {
        // SAFETY: `core` is live and uniquely accessed during startup.
        let ptr = unsafe { NonNull::new(pa_native_protocol_get(core.ptr().as_ptr())) }
            .ok_or(libc::ENOMEM)?;
        Ok(Self(ptr))
    }

    fn as_ptr(&self) -> *mut pa_native_protocol {
        self.0.as_ptr()
    }
}

impl Drop for NativeProtocol {
    fn drop(&mut self) {
        // SAFETY: `self.0` was retained by `pa_native_protocol_get` and outlives the listener.
        unsafe {
            pa_native_protocol_unref(self.0.as_ptr());
        }
    }
}

struct NativeOptions(NonNull<pa_native_options>);

impl NativeOptions {
    fn new() -> Result<Self, i32> {
        // SAFETY: `pa_native_options_new` allocates options or returns null on OOM.
        let ptr = unsafe { NonNull::new(pa_native_options_new()) }.ok_or(libc::ENOMEM)?;
        // SAFETY: `ptr` is uniquely owned before being shared with `accept` callbacks.
        unsafe {
            (*ptr.as_ptr()).auth_anonymous = true;
            (*ptr.as_ptr()).srbchannel = true;
        }
        Ok(Self(ptr))
    }

    fn as_ptr(&self) -> *mut pa_native_options {
        self.0.as_ptr()
    }
}

impl Drop for NativeOptions {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by `pa_native_options_new` and outlives the listener.
        unsafe {
            pa_native_options_unref(self.0.as_ptr());
        }
    }
}

struct Protocol {
    native: NativeProtocol,
    options: NativeOptions,
}

struct PinnedProtocol(NonNull<Protocol>);

impl PinnedProtocol {
    fn new(core: &Core) -> Result<Self, i32> {
        let native = NativeProtocol::get(core)?;
        let options = NativeOptions::new()?;
        let raw = Box::into_raw(Box::new(Protocol { native, options }));
        // SAFETY: `Box::into_raw` always returns a non-null pointer.
        Ok(Self(unsafe { NonNull::new_unchecked(raw) }))
    }

    fn as_ptr(&self) -> *mut Protocol {
        self.0.as_ptr()
    }
}

impl Drop for PinnedProtocol {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `Box::into_raw`; `SocketServer` is dropped before this field
        // so no `accept` callback can dereference it again.
        unsafe {
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

struct SocketServer(NonNull<pa_socket_server>);

impl SocketServer {
    /// # Safety
    /// `api` and `protocol` must outlive `SocketServer`.
    unsafe fn new_unix(
        api: NonNull<pa_mainloop_api>,
        path: &CStr,
        protocol: &PinnedProtocol,
    ) -> Result<Self, i32> {
        // SAFETY: `api` and `path` are valid for the call; `protocol` has a stable heap address.
        let ptr = unsafe { NonNull::new(pa_socket_server_new_unix(api.as_ptr(), path.as_ptr())) }
            .ok_or_else(|| {
            io::Error::last_os_error()
                .raw_os_error()
                .filter(|errno| *errno > 0)
                .unwrap_or(libc::EIO)
        })?;
        // SAFETY: `SocketServer` is dropped before `PinnedProtocol`, so `accept` only observes
        // a live `Protocol`.
        unsafe {
            pa_socket_server_set_callback(ptr.as_ptr(), Some(accept), protocol.as_ptr().cast());
        }
        Ok(Self(ptr))
    }
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        // SAFETY: The mainloop thread is stopped before `SocketServer` drops.
        unsafe {
            pa_socket_server_unref(self.0.as_ptr());
        }
    }
}

unsafe extern "C" fn accept(
    _: *mut pa_socket_server,
    io: *mut pa_iochannel,
    userdata: *mut c_void,
) {
    let Some(protocol) = NonNull::new(userdata.cast::<Protocol>()) else {
        return;
    };
    // SAFETY: Only the PA mainloop calls this callback. The listener is dropped before its Protocol.
    unsafe {
        let protocol = protocol.as_ref();
        pa_native_protocol_connect(protocol.native.as_ptr(), io, protocol.options.as_ptr());
    }
}

struct ClientHookContext {
    activity: Arc<ServerActivity>,
}

struct ClientHooks {
    // Field drop order: disconnect PA hook slots before releasing `_context`.
    _slots: [HookSlot; 2],
    _context: Pinned<ClientHookContext>,
}

impl ClientHooks {
    /// # Safety
    /// Caller holds `core`'s mainloop lock, and `ClientHooks` must drop before `core`.
    unsafe fn connect(core: NonNull<pa_core>, activity: Arc<ServerActivity>) -> Result<Self, i32> {
        let context = Pinned::new(ClientHookContext { activity });
        let userdata = context.as_ptr().cast::<c_void>();
        let raw_core = core.as_ptr();
        // SAFETY: `raw_core` is live under the mainloop lock; `context` has a stable heap address
        // and outlives both slots even if the second `pa_hook_connect` fails.
        let put = unsafe {
            NonNull::new(pa_hook_connect(
                &raw mut (*raw_core).hooks[pa_core_hook_PA_CORE_HOOK_CLIENT_PUT as usize],
                pa_hook_priority_PA_HOOK_LATE,
                Some(Self::on_client_put),
                userdata,
            ))
        }
        .map(HookSlot)
        .ok_or(libc::ENOMEM)?;
        // SAFETY: Same preconditions as `put`.
        let unlink = unsafe {
            NonNull::new(pa_hook_connect(
                &raw mut (*raw_core).hooks[pa_core_hook_PA_CORE_HOOK_CLIENT_UNLINK as usize],
                pa_hook_priority_PA_HOOK_LATE,
                Some(Self::on_client_unlink),
                userdata,
            ))
        }
        .map(HookSlot)
        .ok_or(libc::ENOMEM)?;
        Ok(Self {
            _slots: [put, unlink],
            _context: context,
        })
    }

    unsafe extern "C" fn on_client_put(
        core: *mut c_void,
        _: *mut c_void,
        userdata: *mut c_void,
    ) -> pa_hook_result_t {
        let Some(core) = NonNull::new(core.cast::<pa_core>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        let Some(context) = NonNull::new(userdata.cast::<ClientHookContext>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        // SAFETY: PA fires `PA_CORE_HOOK_CLIENT_PUT` on the mainloop immediately after inserting
        // the client into `core->clients`; `ClientHooks` disconnects slots before dropping context.
        unsafe {
            let count = pa_idxset_size((*core.as_ptr()).clients);
            context.as_ref().activity.set_clients(count);
        }
        pa_hook_result_PA_HOOK_OK
    }

    unsafe extern "C" fn on_client_unlink(
        core: *mut c_void,
        _: *mut c_void,
        userdata: *mut c_void,
    ) -> pa_hook_result_t {
        let Some(core) = NonNull::new(core.cast::<pa_core>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        let Some(context) = NonNull::new(userdata.cast::<ClientHookContext>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        // SAFETY: PA fires `PA_CORE_HOOK_CLIENT_UNLINK` on the mainloop immediately before
        // removing the disconnecting client from `core->clients` (`src/pulsecore/client.c`).
        unsafe {
            let remaining = pa_idxset_size((*core.as_ptr()).clients).saturating_sub(1);
            context.as_ref().activity.set_clients(remaining);
        }
        pa_hook_result_PA_HOOK_OK
    }
}

pub(crate) struct Server {
    // Field drop order after `Server::drop` joins the PA mainloop thread:
    // listener -> client_hooks -> protocol -> source -> sink -> core -> mainloop.
    _listener: SocketServer,
    _client_hooks: ClientHooks,
    _protocol: PinnedProtocol,
    _source: Source,
    _sink: Sink,
    _core: Core,
    mainloop: Mainloop,
}

impl Server {
    #[expect(
        clippy::too_many_arguments,
        reason = "PulseAudio core setup wires independent playback, capture, and server-idle handles"
    )]
    pub(crate) fn start(
        path: &CStr,
        activity: ActivitySender,
        server_activity: Arc<ServerActivity>,
        focus: Arc<FocusState>,
        playback_wake: Arc<WakeEvent>,
        capture_auth: Arc<CaptureAuth>,
        capture_wake: Arc<WakeEvent>,
        callbacks: Arc<dyn AudioCallbacks>,
    ) -> Result<Self, i32> {
        let mainloop = Mainloop::new()?;
        let api = mainloop.api()?;
        // SAFETY: `mainloop` is stored after `core` in `Server` and outlives all local handles on
        // early return.
        let core = unsafe { Core::new(api)? };
        // SAFETY: Startup holds exclusive access to `core` before the mainloop starts, and `core`
        // outlives `sink`.
        let sink = unsafe { Sink::new(core.ptr(), activity, focus, playback_wake)? };
        // SAFETY: Startup holds exclusive access to `core` before the mainloop starts; `source` is
        // created after `sink` (so `core->default_sample_spec` stays stereo and `asl_input` wins
        // as configured default source) and drops before `sink` and `core`.
        let source = unsafe {
            Source::new(
                core.ptr(),
                Arc::clone(&server_activity),
                capture_auth,
                capture_wake,
                callbacks,
            )?
        };
        let protocol = PinnedProtocol::new(&core)?;
        // SAFETY: Startup holds exclusive access to `core` before the mainloop starts;
        // `client_hooks` drops before `protocol` and `core` so teardown emits no callbacks.
        let client_hooks = unsafe { ClientHooks::connect(core.ptr(), server_activity)? };
        // SAFETY: `api` and `protocol` outlive `listener`.
        let listener = unsafe { SocketServer::new_unix(api, path, &protocol)? };
        // SAFETY: `core` and `mainloop` are exclusively owned until `pa_threaded_mainloop_start`.
        unsafe {
            (*core.ptr().as_ptr()).state = pa_core_state_PA_CORE_RUNNING;
            if pa_threaded_mainloop_start(mainloop.as_ptr()) < 0 {
                return Err(libc::EAGAIN);
            }
        }
        Ok(Self {
            _listener: listener,
            _client_hooks: client_hooks,
            _protocol: protocol,
            _source: source,
            _sink: sink,
            _core: core,
            mainloop,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: No external control call overlaps destroy. Stop the PA mainloop thread before
        // Rust drops the fields in reverse dependency order.
        unsafe {
            pa_threaded_mainloop_stop(self.mainloop.as_ptr());
        }
    }
}
