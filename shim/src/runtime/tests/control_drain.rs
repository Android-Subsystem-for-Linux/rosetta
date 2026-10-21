//! 实际 pipe 积压/EOF 与定向 seccomp：静默 ack 不进 read，已读通知保留排空义务。
mod backlog;
mod fixture;
mod read_fault;
mod silent;

use super::{ExecutionThread, ExitKind, Isa, Stop, executable, frame};
use fixture::{Blocked, Fixture};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    thread,
    time::{Duration, Instant},
};
