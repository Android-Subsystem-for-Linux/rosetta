//! 内部 FASYNC 唤醒的真实执行、双源合并与退出；不使用数字 TID 发信号。
mod atomic;
mod coalescing;
mod execution;
mod fixture;
mod lifetime;
mod quiet;
mod race;

use super::{ExecutionThread, ExitKind, Isa, Stop, executable, frame};
use crate::runtime::Wake;
use fixture::Fixture;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
