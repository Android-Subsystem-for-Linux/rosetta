//! 只经公开 Executor 与真实共享协议驱动的 Hosted 功能验收，不访问内部 State。
mod algorithms;
mod call_region;
mod child;
mod coherence;
mod defaults;
mod exclusive;
mod faults;
mod fixture;
mod fragmented;
mod memory;
mod native;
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
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const PAGE: u64 = SYSTRAP_SYSCALL_STUB_MESSAGE_OFFSET as u64;
const STUB: u64 = 1 << 47;
const RW: i32 = libc::PROT_READ | libc::PROT_WRITE;
const RX: i32 = libc::PROT_READ | libc::PROT_EXEC;
const Q_BYTES: u64 = (CONTEXT_QUEUE_SIZE as u64).div_ceil(PAGE) * PAGE;
const CTX_BYTES: u64 = SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64
    * SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES as u64;
const Q_FILE: u64 = 2 * PAGE;
const CTX_FILE: u64 = Q_FILE + Q_BYTES;
const STACK_FILE: u64 = CTX_FILE + CTX_BYTES;
const CODE_FILE: u64 = STACK_FILE + SYSMSG__PER_THREAD_SHARED_STACK_SIZE as u64;
const FIRST: u64 = 0x1000;
const SECOND: u64 = 0x5000;
const LOOP: u64 = 0x7000;
const DATA: u64 = 0x9000;
const CID: u32 = 3;
const TID: u32 = 1;
const CAPACITY: u64 = 64 * PAGE;
