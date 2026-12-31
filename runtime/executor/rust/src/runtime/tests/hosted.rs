//! 只经公开 Executor 与真实共享协议驱动的 Hosted 功能验收，不访问内部 State。
mod call_region;
mod coherence;
mod defaults;
mod direct_syscall;
mod exclusive;
mod faults;
mod fixture;
mod fragmented;
mod memory;
mod native;
mod native_trampoline;
mod priority;
mod regions;
mod workloads;

use crate::{
    bootstrap::{Bootstrap, Ready},
    runtime::{abi::*, hosted::Executor},
    source::Isa,
    state::Frame,
};
use fixture::Fixture;
use memory::Memory;
use prost::Message;
use std::{
    io,
    os::fd::{AsRawFd, IntoRawFd, OwnedFd},
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const PAGE: u64 = GUEST_PAGE_SIZE;
const STUB: u64 = Bootstrap::STUB_START;
const RW: i32 = libc::PROT_READ | libc::PROT_WRITE;
const RX: i32 = libc::PROT_READ | libc::PROT_EXEC;
const CODE_FILE: u64 = PROTOCOL_BYTES;
const FIRST: u64 = 0x1000;
const SECOND: u64 = 0x5000;
const LOOP: u64 = 0x7000;
const DATA: u64 = 0x9000;
const CID: u32 = 3;
const TID: u32 = 0;
const CAPACITY: u64 = 64 * PAGE;
