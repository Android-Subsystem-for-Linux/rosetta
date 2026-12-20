//! RAII wrappers for PulseAudio sink control, poll, hook, and eventfd-wakeup objects.

use super::ffi::*;
use crate::wake::WakeEvent;
use std::{
    ffi::c_void,
    mem::MaybeUninit,
    ops::Deref,
    ptr::{self, NonNull},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Heap-pinned allocation with a stable raw address for PulseAudio `userdata` callbacks.
pub(super) struct Pinned<T>(NonNull<T>);

impl<T> Pinned<T> {
    pub(super) fn new(value: T) -> Self {
        let raw = Box::into_raw(Box::new(value));
        // SAFETY: `Box::into_raw` always returns a non-null pointer.
        Self(unsafe { NonNull::new_unchecked(raw) })
    }

    pub(super) fn as_ptr(&self) -> *mut T {
        self.0.as_ptr()
    }
}

impl<T> Deref for Pinned<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        // SAFETY: `self.0` stays live and immutable-by-contract until `Pinned::drop`.
        unsafe { self.0.as_ref() }
    }
}

impl<T> Drop for Pinned<T> {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `Box::into_raw`; callers ensure all PulseAudio callbacks or
        // threads referencing `as_ptr()` have been detached/joined before dropping `Pinned<T>`.
        unsafe {
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

pub(super) struct RtPoll(NonNull<pa_rtpoll>);

impl RtPoll {
    pub(super) fn new() -> Result<Self, i32> {
        // SAFETY: `pa_rtpoll_new` allocates a new rtpoll or returns null on OOM.
        let ptr = unsafe { NonNull::new(pa_rtpoll_new()) }.ok_or(libc::ENOMEM)?;
        Ok(Self(ptr))
    }

    pub(super) fn as_ptr(&self) -> *mut pa_rtpoll {
        self.0.as_ptr()
    }
}

impl Drop for RtPoll {
    fn drop(&mut self) {
        // SAFETY: `ThreadMq` and `PaSinkHandle` drop before `RtPoll`, and the sink I/O thread has
        // already joined (after freeing its `WakePollItem`).
        unsafe {
            pa_rtpoll_free(self.0.as_ptr());
        }
    }
}

pub(super) struct ThreadMq(NonNull<pa_thread_mq>);

impl ThreadMq {
    /// # Safety
    /// Caller holds `core`'s mainloop lock; `core` and `poll` must outlive `ThreadMq`.
    pub(super) unsafe fn new(core: NonNull<pa_core>, poll: &RtPoll) -> Result<Self, i32> {
        let raw = Box::into_raw(Box::<pa_thread_mq>::new_uninit()).cast::<pa_thread_mq>();
        // SAFETY: `raw` points to valid writable storage for `pa_thread_mq`; `core` and `poll`
        // are live.
        let rc = unsafe { pa_thread_mq_init(raw, (*core.as_ptr()).mainloop, poll.as_ptr()) };
        if rc < 0 {
            // SAFETY: `pa_thread_mq_init` failed so reclaim the uninitialized heap allocation.
            unsafe { drop(Box::from_raw(raw.cast::<MaybeUninit<pa_thread_mq>>())) };
            return Err(libc::ENOMEM);
        }
        // SAFETY: `Box::into_raw` is always non-null and `pa_thread_mq_init` initialized `*raw`.
        Ok(Self(unsafe { NonNull::new_unchecked(raw) }))
    }

    pub(super) fn as_ptr(&self) -> *mut pa_thread_mq {
        self.0.as_ptr()
    }

    pub(super) fn inq(&self) -> *mut pa_asyncmsgq {
        // SAFETY: `self.0` was initialized by `pa_thread_mq_init` and stays live until `Drop`.
        unsafe { (*self.0.as_ptr()).inq }
    }

    pub(super) fn outq(&self) -> *mut pa_asyncmsgq {
        // SAFETY: `self.0` was initialized by `pa_thread_mq_init` and stays live until `Drop`.
        unsafe { (*self.0.as_ptr()).outq }
    }
}

impl Drop for ThreadMq {
    fn drop(&mut self) {
        // SAFETY: The sink thread has joined and `RtPoll` drops after `ThreadMq`.
        unsafe {
            pa_thread_mq_done(self.0.as_ptr());
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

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

pub(super) struct HookSlot(pub(super) NonNull<pa_hook_slot>);

impl Drop for HookSlot {
    fn drop(&mut self) {
        // SAFETY: Dropped under the PA mainloop lock while `core` is alive (and in `Sink::drop`
        // before `pa_sink_unlink`).
        unsafe {
            pa_hook_slot_free(self.0.as_ptr());
        }
    }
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

pub(super) struct WakePollItem {
    item: NonNull<pa_rtpoll_item>,
    _wake: Arc<WakeEvent>,
}

impl WakePollItem {
    /// # Safety
    /// Must be called on the `pa_rtpoll` owner thread and dropped on the same thread before
    /// `pa_rtpoll_free`.
    pub(super) unsafe fn attach(poll: &RtPoll, wake: Arc<WakeEvent>) -> Result<Self, String> {
        // SAFETY: `poll` is owned exclusively by this I/O thread during `run`.
        let item = unsafe {
            NonNull::new(pa_rtpoll_item_new(
                poll.as_ptr(),
                pa_rtpoll_priority_PA_RTPOLL_NORMAL,
                1,
            ))
        }
        .ok_or_else(|| "pa_rtpoll_item_new returned null".to_owned())?;
        let wake_ptr = Arc::as_ptr(&wake).cast_mut().cast::<c_void>();
        // SAFETY: `item` has 1 pollfd slot. `work_cb = None` is skipped by PA (`rtpoll.c:228`)
        // while preserving `work_userdata` for `pa_rtpoll_item_get_work_userdata`; `_wake` keeps
        // `wake_ptr` alive until after `pa_rtpoll_item_free` in `Drop`.
        unsafe {
            let pfd =
                pa_rtpoll_item_get_pollfd(item.as_ptr(), ptr::null_mut()).cast::<libc::pollfd>();
            (*pfd).fd = wake.raw_fd();
            (*pfd).events = libc::POLLIN;
            (*pfd).revents = 0;
            pa_rtpoll_item_set_work_callback(item.as_ptr(), None, wake_ptr);
            pa_rtpoll_item_set_before_callback(
                item.as_ptr(),
                Some(Self::before_cb),
                ptr::null_mut(),
            );
            pa_rtpoll_item_set_after_callback(item.as_ptr(), Some(Self::after_cb), ptr::null_mut());
        }
        Ok(Self { item, _wake: wake })
    }

    unsafe extern "C" fn before_cb(item: *mut pa_rtpoll_item) -> i32 {
        // SAFETY: `item` belongs to our live `WakePollItem` whose `work_userdata` is `&WakeEvent`.
        let Some(wake) =
            (unsafe { NonNull::new(pa_rtpoll_item_get_work_userdata(item).cast::<WakeEvent>()) })
        else {
            return 0;
        };
        // SAFETY: `_wake` keeps `WakeEvent` alive until after `pa_rtpoll_item_free`.
        i32::from(unsafe { wake.as_ref() }.before_poll())
    }

    unsafe extern "C" fn after_cb(item: *mut pa_rtpoll_item) {
        // SAFETY: `item` belongs to our live `WakePollItem` whose `work_userdata` is `&WakeEvent`.
        let Some(wake) =
            (unsafe { NonNull::new(pa_rtpoll_item_get_work_userdata(item).cast::<WakeEvent>()) })
        else {
            return;
        };
        // SAFETY: Query `pollfd` fresh on every callback (`rtpoll.h:75-78`).
        let readable = unsafe {
            let pfd = pa_rtpoll_item_get_pollfd(item, ptr::null_mut()).cast::<libc::pollfd>();
            !pfd.is_null() && ((*pfd).revents & libc::POLLIN) != 0
        };
        // SAFETY: `_wake` keeps `WakeEvent` alive until after `pa_rtpoll_item_free`.
        unsafe { wake.as_ref() }.after_poll(readable);
    }
}

impl Drop for WakePollItem {
    fn drop(&mut self) {
        // SAFETY: Freed on the sink I/O thread before returning and before `RtPoll` drops.
        unsafe {
            pa_rtpoll_item_free(self.item.as_ptr());
        }
    }
}
