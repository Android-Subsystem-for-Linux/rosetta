//! Shared unpoisoning lock extension traits for ASL host media threads.

use std::sync::{
    Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    WaitTimeoutResult,
};
use std::time::Duration;

/// Locks `mutex`, recovering inner state if another thread panicked while holding it.
pub fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Extension trait for recovering poisoned [`Mutex`] guards without panicking.
pub trait MutexUnpoisonExt<T> {
    fn lock_unpoison(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexUnpoisonExt<T> for Mutex<T> {
    fn lock_unpoison(&self) -> MutexGuard<'_, T> {
        lock_unpoison(self)
    }
}

/// Extension trait for recovering poisoned [`RwLock`] guards without panicking.
pub trait RwLockUnpoisonExt<T> {
    fn read_unpoison(&self) -> RwLockReadGuard<'_, T>;
    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T> RwLockUnpoisonExt<T> for RwLock<T> {
    fn read_unpoison(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Extension trait for recovering poisoned [`Condvar`] wait guards without panicking.
pub trait CondvarUnpoisonExt {
    fn wait_unpoison<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T>;
    fn wait_timeout_unpoison<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        dur: Duration,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult);
}

impl CondvarUnpoisonExt for Condvar {
    fn wait_unpoison<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.wait(guard).unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_timeout_unpoison<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        dur: Duration,
    ) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
        self.wait_timeout(guard, dur)
            .unwrap_or_else(PoisonError::into_inner)
    }
}
