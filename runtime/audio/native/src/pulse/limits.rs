use super::ffi::*;
use std::{
    ffi::c_void,
    ptr::{self, NonNull},
};

const MAX_STREAMS_PER_DIRECTION: u32 = 32;
const MAX_SAMPLES: u32 = 32;
// The Native Protocol accepts one uploaded sample of up to 16 MiB.
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;

/// # Safety
/// The caller owns the Core's mainloop lock and `core` remains valid until it destroys its hooks.
pub(super) unsafe fn install(core: NonNull<pa_core>) {
    let core = core.as_ptr();
    // SAFETY: PA created these sets with the core. Both hooks run on its mainloop and are
    // disconnected when the core destroys the hooks. The idxsets outlive all stream creations.
    unsafe {
        for (hook, streams) in [
            (
                pa_core_hook_PA_CORE_HOOK_SINK_INPUT_NEW,
                (*core).sink_inputs,
            ),
            (
                pa_core_hook_PA_CORE_HOOK_SOURCE_OUTPUT_NEW,
                (*core).source_outputs,
            ),
        ] {
            pa_hook_connect(
                &raw mut (*core).hooks[hook as usize],
                pa_hook_priority_PA_HOOK_EARLY,
                Some(limit_streams),
                streams.cast(),
            );
        }
        for hook in [
            pa_core_hook_PA_CORE_HOOK_SAMPLE_CACHE_NEW,
            pa_core_hook_PA_CORE_HOOK_SAMPLE_CACHE_CHANGED,
        ] {
            pa_hook_connect(
                &raw mut (*core).hooks[hook as usize],
                pa_hook_priority_PA_HOOK_LATE,
                Some(trim_samples),
                ptr::null_mut(),
            );
        }
    }
}

unsafe extern "C" fn limit_streams(
    _: *mut c_void,
    _: *mut c_void,
    streams: *mut c_void,
) -> pa_hook_result_t {
    let Some(streams) = NonNull::new(streams) else {
        return pa_hook_result_PA_HOOK_OK;
    };
    // SAFETY: install supplies the idxset corresponding to this direction.
    if unsafe { pa_idxset_size(streams.as_ptr().cast()) } >= MAX_STREAMS_PER_DIRECTION {
        pa_hook_result_PA_HOOK_CANCEL
    } else {
        pa_hook_result_PA_HOOK_OK
    }
}

unsafe extern "C" fn trim_samples(
    core: *mut c_void,
    current: *mut c_void,
    _: *mut c_void,
) -> pa_hook_result_t {
    let Some(core) = NonNull::new(core.cast::<pa_core>()) else {
        return pa_hook_result_PA_HOOK_OK;
    };
    let core = core.as_ptr();
    // SAFETY: NEW and CHANGED run after PA commits the sample and under the mainloop lock.
    // Keep the current entry alive for the caller and other hooks. Removing an older entry
    // fires UNLINK, not either of these hooks. Playback holds its own reference to the PCM.
    unsafe {
        let Some(cache) = NonNull::new((*core).scache) else {
            return pa_hook_result_PA_HOOK_OK;
        };
        while pa_idxset_size(cache.as_ptr()) > MAX_SAMPLES
            || pa_scache_total_size(core) > MAX_CACHED_BYTES
        {
            let mut index = 0;
            let mut entry = pa_idxset_first(cache.as_ptr(), &mut index);
            if entry == current {
                entry = pa_idxset_next(cache.as_ptr(), &mut index);
            }
            if entry.is_null() {
                break;
            }
            let Some(name) = NonNull::new(pa_scache_get_name_by_id(core, index).cast_mut()) else {
                break;
            };
            if pa_scache_remove_item(core, name.as_ptr().cast_const()) < 0 {
                break;
            }
        }
    }
    pa_hook_result_PA_HOOK_OK
}
