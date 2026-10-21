//! 实际内核 altstack 所有权与 SA_ONSTACK；危险信号情形均隔离至有期限子进程。
mod fixture;
mod kernel;
mod lifecycle;
mod on_stack;

use crate::{
    backend::Compiler,
    runtime::{Arena, Executable, ExecutionThread, Stop},
    source::{Isa, Source},
};
use fixture::Fixture;
use kernel::Snapshot;
use std::{
    io,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
