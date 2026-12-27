//! Shared RAII wrappers for PulseAudio pinned callback userdata, poll, thread MQ, hook slots,
//! and eventfd wakeup poll items.

use super::ffi::*;
use crate::wake::WakeEvent;
use std::{
    ffi::c_void,
    mem::MaybeUninit,
    ops::Deref,
    ptr::{self, NonNull},
    sync::Arc,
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
        // SAFETY: `ThreadMq` and sink/source handles drop before `RtPoll`, and the I/O thread has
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
        // SAFETY: The I/O thread has joined and `RtPoll` drops after `ThreadMq`.
        unsafe {
            pa_thread_mq_done(self.0.as_ptr());
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

pub(super) struct HookSlot(pub(super) NonNull<pa_hook_slot>);

impl Drop for HookSlot {
    fn drop(&mut self) {
        // SAFETY: Dropped under the PA mainloop lock while `core` is alive (and before
        // `pa_object_unref(core)`).
        unsafe {
            pa_hook_slot_free(self.0.as_ptr());
        }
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
        // SAFETY: Freed on the I/O thread before returning and before `RtPoll` drops.
        unsafe {
            pa_rtpoll_item_free(self.item.as_ptr());
        }
    }
}
