use super::ffi::*;
use std::{ffi::c_void, ptr};

const MAX_STREAMS_PER_DIRECTION: u32 = 32;
const MAX_SAMPLES: u32 = 32;
// The Native Protocol accepts one uploaded sample of up to 16 MiB.
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;

pub(super) unsafe fn install(core: *mut pa_core) {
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
    // SAFETY: install supplies the idxset corresponding to this direction.
    if unsafe { pa_idxset_size(streams.cast()) } >= MAX_STREAMS_PER_DIRECTION {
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
    let core = core.cast::<pa_core>();
    // SAFETY: NEW and CHANGED run after PA commits the sample and under the mainloop lock.
    // Keep the current entry alive for the caller and other hooks. Removing an older entry
    // fires UNLINK, not either of these hooks. Playback holds its own reference to the PCM.
    unsafe {
        let cache = (*core).scache;
        while pa_idxset_size(cache) > MAX_SAMPLES || pa_scache_total_size(core) > MAX_CACHED_BYTES {
            let mut index = 0;
            let mut entry = pa_idxset_first(cache, &mut index);
            if entry == current {
                entry = pa_idxset_next(cache, &mut index);
            }
            if entry.is_null() {
                break;
            }
            let name = pa_scache_get_name_by_id(core, index);
            if pa_scache_remove_item(core, name) < 0 {
                break;
            }
        }
    }
    pa_hook_result_PA_HOOK_OK
}
