//! RAII wrappers for PulseAudio capture source (`asl_input`) and source-output permission hooks.

use super::{
    ffi::*,
    sink_handles::{HookSlot, Pinned},
};
use crate::{AudioCallbacks, activity::CaptureAuth, wake::WakeEvent};
use std::{ffi::c_void, mem::MaybeUninit, ptr::NonNull, sync::Arc};

pub(super) struct PaSourceHandle(NonNull<pa_source>);

impl PaSourceHandle {
    /// # Safety
    /// Caller holds `core`'s mainloop lock and `core` outlives `PaSourceHandle`.
    pub(super) unsafe fn create(core: NonNull<pa_core>, rate: u32) -> Result<Self, i32> {
        let core = core.as_ptr();
        let mut data = MaybeUninit::<pa_source_new_data>::uninit();
        let data = data.as_mut_ptr();
        let spec = pa_sample_spec {
            format: pa_sample_format_PA_SAMPLE_FLOAT32LE,
            rate,
            channels: 1,
        };
        let mut channel_map = MaybeUninit::<pa_channel_map>::uninit();
        // SAFETY: Fill local mono sample spec and channel map without mutating
        // `core->default_sample_spec`; `pa_source_new` copies them into the created source.
        let source = unsafe {
            pa_channel_map_init_mono(channel_map.as_mut_ptr());
            pa_source_new_data_init(data);
            (*data).driver = c"asl-oboe".as_ptr();
            pa_source_new_data_set_name(data, c"asl_input".as_ptr());
            pa_source_new_data_set_sample_spec(data, &raw const spec);
            pa_source_new_data_set_channel_map(data, channel_map.as_ptr());
            pa_proplist_sets(
                (*data).proplist,
                c"device.description".as_ptr(),
                c"ASL Microphone".as_ptr(),
            );
            let source = pa_source_new(
                core,
                data,
                pa_source_flags_PA_SOURCE_LATENCY
                    | pa_source_flags_PA_SOURCE_HARDWARE
                    | pa_source_flags_PA_SOURCE_DYNAMIC_LATENCY,
            );
            pa_source_new_data_done(data);
            NonNull::new(source)
        };
        source.map(Self).ok_or(libc::EIO)
    }

    pub(super) fn as_ptr(&self) -> *mut pa_source {
        self.0.as_ptr()
    }
}

impl Drop for PaSourceHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `pa_source_new`; if linked, `Source::drop` already
        // unlinked it and joined the source I/O thread.
        unsafe {
            pa_object_unref(self.0.as_ptr().cast());
        }
    }
}

struct SourceHookContext {
    source: *mut pa_source,
    auth: Arc<CaptureAuth>,
    wake: Arc<WakeEvent>,
    callbacks: Arc<dyn AudioCallbacks>,
}

pub(super) struct SourceOutputHooks {
    // Field drop order: disconnect PA hook slots before releasing `_context`.
    _slots: [HookSlot; 4],
    _context: Pinned<SourceHookContext>,
}

impl SourceOutputHooks {
    /// # Safety
    /// Caller holds `core`'s mainloop lock, and `SourceOutputHooks` must drop before `source`
    /// unlinks and before `core` drops.
    pub(super) unsafe fn connect(
        core: NonNull<pa_core>,
        source: *mut pa_source,
        auth: Arc<CaptureAuth>,
        wake: Arc<WakeEvent>,
        callbacks: Arc<dyn AudioCallbacks>,
    ) -> Result<Self, i32> {
        let context = Pinned::new(SourceHookContext {
            source,
            auth,
            wake,
            callbacks,
        });
        let userdata = context.as_ptr().cast::<c_void>();
        let raw_core = core.as_ptr();
        let connect_slot = |hook: pa_core_hook_t,
                            prio: pa_hook_priority_t,
                            cb: pa_hook_cb_t|
         -> Result<HookSlot, i32> {
            // SAFETY: `raw_core` is live under the mainloop lock; `context` has a stable heap
            // address and outlives all slots even on partial initialization failure.
            unsafe {
                NonNull::new(pa_hook_connect(
                    &raw mut (*raw_core).hooks[hook as usize],
                    prio,
                    cb,
                    userdata,
                ))
            }
            .map(HookSlot)
            .ok_or(libc::ENOMEM)
        };

        let fixate = connect_slot(
            pa_core_hook_PA_CORE_HOOK_SOURCE_OUTPUT_FIXATE,
            pa_hook_priority_PA_HOOK_EARLY,
            Some(Self::on_fixate),
        )?;
        let put = connect_slot(
            pa_core_hook_PA_CORE_HOOK_SOURCE_OUTPUT_PUT,
            pa_hook_priority_PA_HOOK_LATE,
            Some(Self::on_put),
        )?;
        let state_changed = connect_slot(
            pa_core_hook_PA_CORE_HOOK_SOURCE_OUTPUT_STATE_CHANGED,
            pa_hook_priority_PA_HOOK_LATE,
            Some(Self::on_activated),
        )?;
        let move_finish = connect_slot(
            pa_core_hook_PA_CORE_HOOK_SOURCE_OUTPUT_MOVE_FINISH,
            pa_hook_priority_PA_HOOK_LATE,
            Some(Self::on_activated),
        )?;
        Ok(Self {
            _slots: [fixate, put, state_changed, move_finish],
            _context: context,
        })
    }

    unsafe extern "C" fn on_fixate(
        _: *mut c_void,
        call_data: *mut c_void,
        userdata: *mut c_void,
    ) -> pa_hook_result_t {
        let Some(data) = NonNull::new(call_data.cast::<pa_source_output_new_data>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        let Some(context) = NonNull::new(userdata.cast::<SourceHookContext>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        // SAFETY: PA invokes core hooks on the mainloop with a valid `pa_source_output_new_data`,
        // and `SourceOutputHooks` disconnects all slots before freeing `SourceHookContext`.
        unsafe {
            let ctx = context.as_ref();
            if (*data.as_ptr()).source != ctx.source {
                return pa_hook_result_PA_HOOK_OK;
            }
            if !ctx.callbacks.has_record_audio_permission() {
                return pa_hook_result_PA_HOOK_CANCEL;
            }
        }
        pa_hook_result_PA_HOOK_OK
    }

    unsafe extern "C" fn on_put(
        _: *mut c_void,
        call_data: *mut c_void,
        userdata: *mut c_void,
    ) -> pa_hook_result_t {
        let Some(output) = NonNull::new(call_data.cast::<pa_source_output>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        let Some(context) = NonNull::new(userdata.cast::<SourceHookContext>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        // SAFETY: PA invokes core hooks on the mainloop with a valid `pa_source_output`, and
        // `SourceOutputHooks` disconnects all slots before freeing `SourceHookContext`.
        unsafe {
            let ctx = context.as_ref();
            let raw = output.as_ptr();
            if (*raw).source == ctx.source
                && (*raw).state == pa_source_output_state_PA_SOURCE_OUTPUT_RUNNING
            {
                ctx.wake.signal();
            }
        }
        pa_hook_result_PA_HOOK_OK
    }

    unsafe extern "C" fn on_activated(
        _: *mut c_void,
        call_data: *mut c_void,
        userdata: *mut c_void,
    ) -> pa_hook_result_t {
        let Some(output) = NonNull::new(call_data.cast::<pa_source_output>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        let Some(context) = NonNull::new(userdata.cast::<SourceHookContext>()) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        // SAFETY: PA invokes core hooks on the mainloop with a valid `pa_source_output`, and
        // `SourceOutputHooks` disconnects all slots before freeing `SourceHookContext`.
        unsafe {
            let ctx = context.as_ref();
            let raw = output.as_ptr();
            if (*raw).source == ctx.source
                && (*raw).state == pa_source_output_state_PA_SOURCE_OUTPUT_RUNNING
            {
                if !ctx.callbacks.has_record_audio_permission() {
                    let _ = ctx.auth.set_authorized(false);
                }
                ctx.wake.signal();
            }
        }
        pa_hook_result_PA_HOOK_OK
    }
}
