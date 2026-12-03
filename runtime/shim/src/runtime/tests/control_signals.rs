//! 未绑定 Host 线程的 SIGCHLD 处置与真实子进程回收；不冒充 guest 信号。
mod child_process;
mod defaults;
mod fixture;
mod oneshot;

use crate::runtime::ExecutionThread;
use child_process::Child;
use fixture::{Action, Fixture};
use std::{
    io, thread,
    time::{Duration, Instant},
};
