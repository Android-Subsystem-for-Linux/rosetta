//! Unpoisoning `std::sync` helpers and extension traits shared across ASL host and guest crates.

use std::sync::{
    Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    WaitTimeoutResult,
};
use std::time::Duration;

/// Locks `mutex`, recovering inner state if another thread panicked while holding it.
pub fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Acquires a shared read lock on `lock`, recovering inner state if poisoned.
pub fn read_unpoison<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Acquires an exclusive write lock on `lock`, recovering inner state if poisoned.
pub fn write_unpoison<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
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
        read_unpoison(self)
    }

    fn write_unpoison(&self) -> RwLockWriteGuard<'_, T> {
        write_unpoison(self)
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
        write_unpoison,
    };

    #[test]
    fn mutex_recovers_after_poison() {
        let m = Arc::new(Mutex::new(1u32));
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
    }

    #[test]
    fn rwlock_recovers_after_poison() {
        let lock = Arc::new(RwLock::new(10u32));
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
        *write_unpoison(&lock) = 100;
        assert_eq!(*lock.write_unpoison(), 100);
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
