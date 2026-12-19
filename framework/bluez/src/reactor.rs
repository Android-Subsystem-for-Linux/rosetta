//! Single-threaded reactor thread hosting BlueZ LGPL-2.1+ shared ATT/GATT state.

use std::{
    ffi::c_void,
    sync::{Condvar, Mutex, PoisonError, mpsc},
    thread::{self, JoinHandle},
};

use crate::{BluezError, sys};

/// Serializes process-wide reactor lifetimes while keeping `BluezReactor: Send`.
static REACTOR_STATE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Handle to the running `asl-bt-reactor` thread. Dropping stops and joins the thread.
pub struct BluezReactor {
    join: Option<JoinHandle<()>>,
}

/// Cloneable sender for posting closures onto the reactor thread from any Tokio/worker thread.
#[derive(Clone, Default)]
pub struct ReactorPoster {
    _private: (),
}

fn set_reactor_active(want: bool) {
    let (lock, cvar) = &REACTOR_STATE;
    let mut active = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if want {
        while *active {
            active = cvar.wait(active).unwrap_or_else(PoisonError::into_inner);
        }
        *active = true;
    } else {
        *active = false;
        cvar.notify_one();
    }
}

impl BluezReactor {
    /// Initializes and spawns the single `asl-bt-reactor` thread.
    pub fn start() -> Result<(Self, ReactorPoster), BluezError> {
        set_reactor_active(true);
        // SAFETY: `REACTOR_STATE` guarantees no concurrent reactor is initialized or running.
        let rc = unsafe { sys::bluez_reactor_init() };
        if rc != 0 {
            set_reactor_active(false);
            return Err(BluezError::ReactorInit { errno: -rc });
        }

        let join = thread::Builder::new()
            .name("asl-bt-reactor".to_owned())
            .spawn(|| {
                // SAFETY: `bluez_reactor_init` succeeded; `bluez_reactor_run` owns the epoll loop.
                unsafe { sys::bluez_reactor_run() };
            })
            .map_err(|err| {
                // SAFETY: Reactor initialized but thread failed to start; stop and drain cleanup.
                unsafe {
                    sys::bluez_reactor_stop();
                    sys::bluez_reactor_run();
                }
                set_reactor_active(false);
                BluezError::ReactorSpawn(err.to_string())
            })?;

        Ok((Self { join: Some(join) }, ReactorPoster { _private: () }))
    }

    /// Stops the reactor loop and joins the reactor thread.
    pub fn stop(&mut self) {
        if let Some(handle) = self.join.take() {
            // SAFETY: Thread-safe wake-and-stop signal for the active reactor.
            unsafe { sys::bluez_reactor_stop() };
            let _ = handle.join();
            set_reactor_active(false);
        }
    }
}

impl Drop for BluezReactor {
    fn drop(&mut self) {
        self.stop();
    }
}

impl ReactorPoster {
    /// Posts `task` to execute on the `asl-bt-reactor` thread in FIFO order.
    pub fn post<F: FnOnce() + Send + 'static>(&self, task: F) -> Result<(), BluezError> {
        let raw = Box::into_raw(Box::new(Box::new(task) as Box<dyn FnOnce() + Send>)).cast();
        // SAFETY: `raw` is reclaimed by `run_posted_box` or immediately below if rejected.
        if !unsafe { sys::bluez_reactor_post(Some(run_posted_box), raw) } {
            // SAFETY: Reactor rejected the task, so `raw` was never scheduled.
            unsafe { drop(Box::from_raw(raw.cast::<Box<dyn FnOnce() + Send>>())) };
            return Err(BluezError::ReactorStopped);
        }
        Ok(())
    }

    /// Posts `task` onto the reactor thread and blocks until it returns its result.
    pub fn call_sync<F, R>(&self, task: F) -> Result<R, BluezError>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        self.post(move || {
            let _ = tx.send(task());
        })?;
        rx.recv().map_err(|_| BluezError::ReactorStopped)
    }

    /// Waits until all previously posted tasks have executed on the reactor thread.
    pub fn sync_barrier(&self) -> Result<(), BluezError> {
        self.call_sync(|| ())
    }
}

unsafe extern "C" fn run_posted_box(user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` was produced by `Box::into_raw` in `ReactorPoster::post`.
        let task = unsafe { Box::from_raw(user_data.cast::<Box<dyn FnOnce() + Send>>()) };
        task();
    }
}
