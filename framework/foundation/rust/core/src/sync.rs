//! Unpoisoning `std::sync` helpers and extension traits shared across ASL host and guest crates.

use std::sync::{
    Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError, WaitTimeoutResult,
};
use std::time::Duration;

/// Locks `mutex`, recovering inner state if another thread panicked while holding it.
pub fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Attempts to lock `mutex` without blocking, recovering inner state if poisoned.
/// Returns `None` only when the mutex is currently held by another thread.
pub fn try_lock_unpoison<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Acquires a shared read lock on `lock`, recovering inner state if poisoned.
pub fn read_unpoison<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Attempts to acquire a shared read lock on `lock` without blocking, recovering if poisoned.
/// Returns `None` only when blocked by a writer.
pub fn try_read_unpoison<T>(lock: &RwLock<T>) -> Option<RwLockReadGuard<'_, T>> {
    match lock.try_read() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Acquires an exclusive write lock on `lock`, recovering inner state if poisoned.
pub fn write_unpoison<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// Attempts to acquire an exclusive write lock on `lock` without blocking, recovering if poisoned.
/// Returns `None` only when blocked by another reader or writer.
pub fn try_write_unpoison<T>(lock: &RwLock<T>) -> Option<RwLockWriteGuard<'_, T>> {
    match lock.try_write() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Extension trait for recovering poisoned [`Mutex`] guards without panicking.
pub trait MutexUnpoisonExt<T> {
    fn lock_unpoison(&self) -> MutexGuard<'_, T>;
    fn try_lock_unpoison(&self) -> Option<MutexGuard<'_, T>>;
}

impl<T> MutexUnpoisonExt<T> for Mutex<T> {
    fn lock_unpoison(&self) -> MutexGuard<'_, T> {
        lock_unpoison(self)
    }

    fn try_lock_unpoison(&self) -> Option<MutexGuard<'_, T>> {
        try_lock_unpoison(self)
    }
}

/// Extension trait for recovering poisoned [`RwLock`] guards without panicking.
pub trait RwLockUnpoisonExt<T> {
    fn read_unpoison(&self) -> RwLockReadGuard<'_, T>;
    fn try_read_unpoison(&self) -> Option<RwLockReadGuard<'_, T>>;
    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T>;
    fn try_write_unpoison(&self) -> Option<RwLockWriteGuard<'_, T>>;
}

impl<T> RwLockUnpoisonExt<T> for RwLock<T> {
    fn read_unpoison(&self) -> RwLockReadGuard<'_, T> {
        read_unpoison(self)
    }

    fn try_read_unpoison(&self) -> Option<RwLockReadGuard<'_, T>> {
        try_read_unpoison(self)
    }

    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T> {
        write_unpoison(self)
    }

    fn try_write_unpoison(&self) -> Option<RwLockWriteGuard<'_, T>> {
        try_write_unpoison(self)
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex, RwLock};
    use std::thread;
    use std::time::Duration;

    use super::{
        CondvarUnpoisonExt, MutexUnpoisonExt, RwLockUnpoisonExt, lock_unpoison, read_unpoison,
        try_lock_unpoison, try_read_unpoison, try_write_unpoison, write_unpoison,
    };

    #[test]
    fn mutex_recovers_after_poison() {
        let m = Arc::new(Mutex::new(1u32));
        let held = m.lock().unwrap();
        assert!(try_lock_unpoison(&m).is_none());
        assert!(m.try_lock_unpoison().is_none());
        drop(held);

        let m2 = Arc::clone(&m);
        let _ = thread::spawn(move || {
            let mut guard = m2.lock().unwrap();
            *guard = 42;
            panic!("intentional poison");
        })
        .join();
        assert!(m.is_poisoned());
        assert_eq!(*lock_unpoison(&m), 42);
        assert_eq!(*m.lock_unpoison(), 42);
        assert_eq!(*try_lock_unpoison(&m).expect("recovered try_lock"), 42);
        assert_eq!(*m.try_lock_unpoison().expect("recovered ext try_lock"), 42);
    }

    #[test]
    fn rwlock_recovers_after_poison() {
        let lock = Arc::new(RwLock::new(10u32));
        let held_write = lock.write().unwrap();
        assert!(try_read_unpoison(&lock).is_none());
        assert!(try_write_unpoison(&lock).is_none());
        drop(held_write);

        let lock2 = Arc::clone(&lock);
        let _ = thread::spawn(move || {
            let mut guard = lock2.write().unwrap();
            *guard = 99;
            panic!("intentional poison");
        })
        .join();
        assert!(lock.is_poisoned());
        assert_eq!(*read_unpoison(&lock), 99);
        assert_eq!(*lock.read_unpoison(), 99);
        assert_eq!(*try_read_unpoison(&lock).expect("recovered try_read"), 99);
        assert_eq!(
            *lock.try_read_unpoison().expect("recovered ext try_read"),
            99
        );
        *write_unpoison(&lock) = 100;
        assert_eq!(*lock.write_unpoison(), 100);
        *try_write_unpoison(&lock).expect("recovered try_write") = 101;
        assert_eq!(
            *lock.try_write_unpoison().expect("recovered ext try_write"),
            101
        );
    }

    #[test]
    fn condvar_wait_timeout_recovers_after_poison() {
        let pair = Arc::new((Mutex::new(false), Condvar::new()));
        let pair2 = Arc::clone(&pair);
        let _ = thread::spawn(move || {
            let _guard = pair2.0.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        let guard = pair.0.lock_unpoison();
        let (guard, result) = pair
            .1
            .wait_timeout_unpoison(guard, Duration::from_millis(1));
        assert!(!*guard);
        assert!(result.timed_out());
    }
}
