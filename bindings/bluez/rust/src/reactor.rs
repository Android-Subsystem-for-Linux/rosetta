//! Single-threaded reactor thread hosting BlueZ LGPL-2.1+ shared ATT/GATT state.

use std::{
    ffi::c_void,
    sync::{
        Condvar, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use crate::{BluezError, sys};

struct ReactorLifecycle {
    running: bool,
    active_gen: Option<u64>,
}

/// Serializes process-wide reactor lifetimes while keeping `BluezReactor: Send`
/// and fencing stale `ReactorPoster` handles across reactor restarts.
static REACTOR_STATE: (Mutex<ReactorLifecycle>, Condvar) = (
    Mutex::new(ReactorLifecycle {
        running: false,
        active_gen: None,
    }),
    Condvar::new(),
);
static NEXT_REACTOR_GEN: AtomicU64 = AtomicU64::new(1);

/// Handle to the running `asl-bt-reactor` thread. Dropping stops and joins the thread.
pub struct BluezReactor {
    generation: u64,
    join: Option<JoinHandle<()>>,
}

/// Cloneable sender for posting closures onto one specific reactor generation.
#[derive(Clone)]
pub struct ReactorPoster {
    generation: u64,
}

impl BluezReactor {
    /// Initializes and spawns the single `asl-bt-reactor` thread.
    pub fn start() -> Result<(Self, ReactorPoster), BluezError> {
        let generation = NEXT_REACTOR_GEN.fetch_add(1, Ordering::Relaxed);
        let (lock, cvar) = &REACTOR_STATE;
        {
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            while state.running {
                state = cvar.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
            // SAFETY: `state.running == false` guarantees no concurrent reactor is initialized.
            let rc = unsafe { sys::bluez_reactor_init() };
            if rc != 0 {
                return Err(BluezError::ReactorInit { errno: -rc });
            }
            state.running = true;
            state.active_gen = Some(generation);
        }

        let join = thread::Builder::new()
            .name("asl-bt-reactor".to_owned())
            .spawn(|| {
                // SAFETY: `bluez_reactor_init` succeeded; `bluez_reactor_run` owns the epoll loop.
                unsafe { sys::bluez_reactor_run() };
            })
            .map_err(|err| {
                {
                    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    state.active_gen = None;
                    // SAFETY: Reactor initialized but thread failed to start; stop and drain cleanup.
                    unsafe {
                        sys::bluez_reactor_stop();
                        sys::bluez_reactor_run();
                    }
                    state.running = false;
                    cvar.notify_one();
                }
                BluezError::ReactorSpawn(err.to_string())
            })?;

        Ok((
            Self {
                generation,
                join: Some(join),
            },
            ReactorPoster { generation },
        ))
    }

    /// Stops the reactor loop and joins the reactor thread.
    pub fn stop(&mut self) {
        if let Some(handle) = self.join.take() {
            let (lock, cvar) = &REACTOR_STATE;
            {
                let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                if state.active_gen == Some(self.generation) {
                    state.active_gen = None;
                }
                // SAFETY: Thread-safe wake-and-stop signal for the active reactor.
                unsafe { sys::bluez_reactor_stop() };
            }
            let _ = handle.join();
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.running = false;
            cvar.notify_one();
        }
    }
}

impl Drop for BluezReactor {
    fn drop(&mut self) {
        self.stop();
    }
}

impl ReactorPoster {
    /// Posts `task` to execute on the owning `asl-bt-reactor` generation in FIFO order.
    pub fn post<F: FnOnce() + Send + 'static>(&self, task: F) -> Result<(), BluezError> {
        let state = REACTOR_STATE
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.active_gen != Some(self.generation) {
            return Err(BluezError::ReactorStopped);
        }
        let raw = Box::into_raw(Box::new(Box::new(task) as Box<dyn FnOnce() + Send>)).cast();
        // SAFETY: `raw` is reclaimed by `run_posted_box` or immediately below if rejected.
        // Holding `REACTOR_STATE.0` prevents this generation from stopping/restarting mid-post.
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
}

unsafe extern "C" fn run_posted_box(user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` was produced by `Box::into_raw` in `ReactorPoster::post`.
        let task = unsafe { Box::from_raw(user_data.cast::<Box<dyn FnOnce() + Send>>()) };
        task();
    }
}
