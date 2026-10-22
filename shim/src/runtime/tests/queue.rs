//! 独立 Rust queue API 验证；手工 producer 不代替原 Go peer 互通。
mod claims;
mod completion;
mod entry_cost;
mod fixture;
mod lifecycle;
mod peer;
mod validation;

use crate::{
    ir::ExitKind,
    runtime::{
        RunControl, Stop,
        abi::*,
        files::{FileResource, Table},
        memory::AddressSpace,
        queue::{Queue, Thread as QueueThread},
    },
    source::Isa,
    state::Frame,
};
use fixture::Fixture;
use peer::Peer;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const PAGE: u64 = 4096;
const STRIDE: u64 = SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT as u64;
const COUNT: u32 = SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES;
const Q_BYTES: u64 = (CONTEXT_QUEUE_SIZE as u64).div_ceil(PAGE) * PAGE;
const CTX_BYTES: u64 = STRIDE * COUNT as u64;
const MSG_OFFSET: u64 = Q_BYTES + CTX_BYTES;
const TOTAL: u64 = MSG_OFFSET + 2 * PAGE;
const STUB: u64 = 1 << 47;
const Q_LOGICAL: u64 = STUB;
const CTX_LOGICAL: u64 = STUB + Q_BYTES;

#[cfg(target_os = "android")]
const FPCR_OFFSET: usize = std::mem::offset_of!(ndk_sys::fpsimd_context, fpcr)
    - std::mem::offset_of!(ndk_sys::fpsimd_context, fpsr);
#[cfg(target_os = "android")]
const Q_OFFSET: usize = std::mem::offset_of!(ndk_sys::fpsimd_context, vregs)
    - std::mem::offset_of!(ndk_sys::fpsimd_context, fpsr);
#[cfg(target_os = "linux")]
const FPCR_OFFSET: usize = std::mem::offset_of!(libc::user_fpsimd_struct, fpcr)
    - std::mem::offset_of!(libc::user_fpsimd_struct, fpsr);
#[cfg(target_os = "linux")]
const Q_OFFSET: usize = FPCR_OFFSET + size_of::<u32>();
const FP_BYTES: usize = Q_OFFSET + size_of::<[[u8; 16]; 32]>();
