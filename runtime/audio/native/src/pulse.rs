mod limits;
mod sink;

use crate::{FocusMode, activity::ActivitySender};
use ffi::*;
use sink::Sink;
use std::{
    ffi::{CStr, c_void},
    io, ptr,
    sync::{Arc, OnceLock},
};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    unsafe_op_in_unsafe_fn,
    unnecessary_transmutes,
    unused_imports,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    reason = "bindgen output from the pinned PulseAudio internal C headers"
)]
mod ffi {
    include!(concat!(env!("OUT_DIR"), "/pulse.rs"));
}

struct Protocol {
    native: *mut pa_native_protocol,
    options: *mut pa_native_options,
}

unsafe extern "C" fn accept(
    _: *mut pa_socket_server,
    io: *mut pa_iochannel,
    userdata: *mut c_void,
) {
    // SAFETY: Only the PA mainloop calls this callback. The listener is dropped before its Protocol.
    unsafe {
        let protocol = &*userdata.cast::<Protocol>();
        pa_native_protocol_connect(protocol.native, io, protocol.options);
    }
}

pub(crate) struct Server {
    mainloop: *mut pa_threaded_mainloop,
    core: *mut pa_core,
    protocol: Protocol,
    listener: *mut pa_socket_server,
    sink: Option<Sink>,
}

impl Server {
    pub(crate) fn start(path: &CStr, activity: Arc<ActivitySender>) -> Result<Box<Self>, i32> {
        // SAFETY: Setup is exclusive until the mainloop starts. The boxed Server stays
        // at the same address while its listener points into protocol. Drop also unwinds
        // partially constructed instances in reverse dependency order.
        unsafe {
            let mainloop = pa_threaded_mainloop_new();
            if mainloop.is_null() {
                return Err(libc::ENOMEM);
            }
            let mut server = Box::new(Self {
                mainloop,
                core: ptr::null_mut(),
                protocol: Protocol {
                    native: ptr::null_mut(),
                    options: ptr::null_mut(),
                },
                listener: ptr::null_mut(),
                sink: None,
            });
            pa_threaded_mainloop_set_name(mainloop, c"rosetta-pa".as_ptr());
            let api = pa_threaded_mainloop_get_api(mainloop);
            let core = pa_core_new(api, true, true, 4 * 1024 * 1024);
            if core.is_null() {
                return Err(libc::ENOMEM);
            }
            server.core = core;
            // The CPU mixer function tables and the first memblock pool allocation
            // initialize process-wide state. Publish both before any sink thread runs.
            static CPU: OnceLock<pa_cpu_info> = OnceLock::new();
            let cpu = CPU.get_or_init(|| {
                let mut info = std::mem::zeroed();
                pa_cpu_init(&mut info);
                let warm = pa_memblock_new_pool((*core).mempool, 8);
                if !warm.is_null() {
                    pa_memblock_unref(warm);
                }
                info
            });
            (*core).cpu_info = *cpu;
            (*core).set_disallow_module_loading(true);
            (*core).set_disallow_exit(true);
            (*core).set_flat_volumes(false);
            limits::install(core);
            server.sink = Some(Sink::new(core, activity)?);
            server.protocol.native = pa_native_protocol_get(core);
            server.protocol.options = pa_native_options_new();
            (*server.protocol.options).auth_anonymous = true;
            (*server.protocol.options).srbchannel = true;
            server.listener = pa_socket_server_new_unix(api, path.as_ptr());
            if server.listener.is_null() {
                return Err(io::Error::last_os_error()
                    .raw_os_error()
                    .filter(|errno| *errno > 0)
                    .unwrap_or(libc::EIO));
            }
            pa_socket_server_set_callback(
                server.listener,
                Some(accept),
                ptr::from_mut(&mut server.protocol).cast(),
            );
            (*core).state = pa_core_state_PA_CORE_RUNNING;
            if pa_threaded_mainloop_start(mainloop) < 0 {
                return Err(libc::EAGAIN);
            }
            Ok(server)
        }
    }

    pub(crate) fn set_focus(&self, mode: FocusMode) {
        // SAFETY: The caller serializes destruction. The mainloop lock protects the sink control queue.
        unsafe {
            pa_threaded_mainloop_lock(self.mainloop);
        }
        if let Some(sink) = &self.sink {
            sink.set_focus(mode);
        }
        // SAFETY: Paired on the same thread.
        unsafe {
            pa_threaded_mainloop_unlock(self.mainloop);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: No external control call overlaps destroy. Join the PA event loop,
        // then disconnect clients before unlinking the sink and joining its renderer.
        unsafe {
            pa_threaded_mainloop_stop(self.mainloop);
            if !self.listener.is_null() {
                pa_socket_server_unref(self.listener);
            }
            if !self.protocol.native.is_null() {
                pa_native_protocol_unref(self.protocol.native);
            }
            if !self.protocol.options.is_null() {
                pa_native_options_unref(self.protocol.options);
            }
            drop(self.sink.take());
            if !self.core.is_null() {
                pa_scache_free_all(self.core);
                pa_object_unref(self.core.cast());
            }
            pa_threaded_mainloop_free(self.mainloop);
        }
    }
}
