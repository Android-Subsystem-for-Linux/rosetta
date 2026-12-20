//! One-shot initialized callback slot for Oboe's serialized, non-reentrant data callbacks.

use std::{
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, Ordering},
};

/// Encapsulates Oboe's single-thread, non-reentrant data callback ownership of a stream endpoint.
pub(crate) struct CallbackSlot<T> {
    inner: UnsafeCell<Option<T>>,
    initialized: AtomicBool,
}

// SAFETY: `init` runs once on the opening thread before `stream.start()` begins callbacks,
// published via `initialized` (`Release`/`Acquire`). Thereafter only Oboe's serialized data
// callback thread calls `with_mut`, and the owning device closes `stream` before `CallbackState`
// drops. `T: Send` permits moving `T` from the opening thread to Oboe's callback thread.
unsafe impl<T: Send> Sync for CallbackSlot<T> {}

impl<T> CallbackSlot<T> {
    pub(crate) fn new() -> Self {
        Self {
            inner: UnsafeCell::new(None),
            initialized: AtomicBool::new(false),
        }
    }

    /// # Safety
    /// Must be called at most once before the Oboe stream starts and while no callback can run.
    pub(crate) unsafe fn init(&self, value: T) {
        // SAFETY: Caller guarantees exclusive access prior to starting Oboe callbacks.
        unsafe {
            *self.inner.get() = Some(value);
        }
        self.initialized.store(true, Ordering::Release);
    }

    /// # Safety
    /// Must only be called from Oboe's serialized, non-reentrant `on_audio_ready` callback.
    pub(crate) unsafe fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        if !self.initialized.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: `Acquire` pairs with `init`'s `Release`, and Oboe serializes data callbacks.
        unsafe { (*self.inner.get()).as_mut().map(f) }
    }
}
