//! RAII wrappers for PulseAudio playback sink (`asl_output`) and sink-input hooks.

use super::{
    ffi::*,
    handles::{HookSlot, Pinned},
};
use crate::wake::WakeEvent;
use std::{
    ffi::c_void,
    mem::MaybeUninit,
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) struct PaSinkHandle(NonNull<pa_sink>);

impl PaSinkHandle {
    /// # Safety
    /// Caller holds `core`'s mainloop lock and `core` outlives `PaSinkHandle`.
    pub(super) unsafe fn create(core: NonNull<pa_core>, rate: u32) -> Result<Self, i32> {
        let core = core.as_ptr();
        let mut data = MaybeUninit::<pa_sink_new_data>::uninit();
        let data = data.as_mut_ptr();
        // SAFETY: These PA initializers fill caller-owned structures; `pa_sink_new` copies them.
        let sink = unsafe {
            (*core).default_sample_spec = pa_sample_spec {
                format: pa_sample_format_PA_SAMPLE_FLOAT32LE,
                rate,
                channels: 2,
            };
            pa_channel_map_init_stereo(&raw mut (*core).default_channel_map);
            pa_sink_new_data_init(data);
            (*data).driver = c"asl-oboe".as_ptr();
            pa_sink_new_data_set_name(data, c"asl_output".as_ptr());
            pa_sink_new_data_set_sample_spec(data, &raw const (*core).default_sample_spec);
            pa_sink_new_data_set_channel_map(data, &raw const (*core).default_channel_map);
            pa_proplist_sets(
                (*data).proplist,
                c"device.description".as_ptr(),
                c"ASL Audio".as_ptr(),
            );
            let sink = pa_sink_new(
                core,
                data,
                pa_sink_flags_PA_SINK_LATENCY
                    | pa_sink_flags_PA_SINK_HARDWARE
                    | pa_sink_flags_PA_SINK_DYNAMIC_LATENCY,
            );
            pa_sink_new_data_done(data);
            NonNull::new(sink)
        };
        sink.map(Self).ok_or(libc::EIO)
    }

    pub(super) fn as_ptr(&self) -> *mut pa_sink {
        self.0.as_ptr()
    }
}

impl Drop for PaSinkHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `pa_sink_new`; if linked, `Sink::drop` already unlinked
        // it and joined the sink I/O thread.
        unsafe {
            pa_object_unref(self.0.as_ptr().cast());
        }
    }
}

struct HookContext {
    start_generation: Arc<AtomicU64>,
    wake: Arc<WakeEvent>,
}

pub(super) struct SinkInputHooks {
    // Field drop order: disconnect PA hook slots before releasing `_context`.
    _slots: [HookSlot; 2],
    _context: Pinned<HookContext>,
}

impl SinkInputHooks {
    /// # Safety
    /// Caller holds `core`'s mainloop lock, and `SinkInputHooks` must drop before `core`.
    pub(super) unsafe fn connect(
        core: NonNull<pa_core>,
        start_generation: Arc<AtomicU64>,
        wake: Arc<WakeEvent>,
    ) -> Result<Self, i32> {
        let context = Pinned::new(HookContext {
            start_generation,
            wake,
        });
        let userdata = context.as_ptr().cast::<c_void>();
        let raw_core = core.as_ptr();
        // SAFETY: `raw_core` is live under the mainloop lock; `context` has a stable heap address
        // and outlives both slots even if the second `pa_hook_connect` fails.
        let put = unsafe {
            NonNull::new(pa_hook_connect(
                &raw mut (*raw_core).hooks[pa_core_hook_PA_CORE_HOOK_SINK_INPUT_PUT as usize],
                pa_hook_priority_PA_HOOK_LATE,
                Some(Self::on_sink_input_active),
                userdata,
            ))
        }
        .map(HookSlot)
        .ok_or(libc::ENOMEM)?;
        // SAFETY: Same preconditions as `put`.
        let state_changed = unsafe {
            NonNull::new(pa_hook_connect(
                &raw mut (*raw_core).hooks
                    [pa_core_hook_PA_CORE_HOOK_SINK_INPUT_STATE_CHANGED as usize],
                pa_hook_priority_PA_HOOK_LATE,
                Some(Self::on_sink_input_active),
                userdata,
            ))
        }
        .map(HookSlot)
        .ok_or(libc::ENOMEM)?;
        Ok(Self {
            _slots: [put, state_changed],
            _context: context,
        })
    }

    unsafe extern "C" fn on_sink_input_active(
        _: *mut c_void,
        call_data: *mut c_void,
        userdata: *mut c_void,
    ) -> pa_hook_result_t {
        let Some(input) = NonNull::new(call_data.cast::<pa_sink_input>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        let Some(context) = NonNull::new(userdata.cast::<HookContext>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        // SAFETY: PA invokes core hooks on the mainloop with a valid `pa_sink_input`, and
        // `SinkInputHooks` disconnects both slots before freeing `HookContext`.
        unsafe {
            if (*input.as_ptr()).state == pa_sink_input_state_PA_SINK_INPUT_RUNNING {
                let ctx = context.as_ref();
                ctx.start_generation.fetch_add(1, Ordering::Release);
                ctx.wake.signal();
            }
        }
        pa_hook_result_PA_HOOK_OK
    }
}
