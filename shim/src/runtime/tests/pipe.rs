//! 真实 pipe/F_OWNER 与终止信号；每例独立进程、握手后动作并实际 reap。
mod child;
mod errors;
mod kernel;
mod kill;
mod receiver;
mod reentry;
mod validation;

use crate::runtime::{
    KillReceiver,
    signal::pipe::{Drain, ThreadReceiver},
};
use child::{Action, Expected, Fixture};
use kernel::{Mask, Pipe};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use linux_raw_sys::general as uapi;
#[cfg(target_os = "android")]
use ndk_sys as uapi;
