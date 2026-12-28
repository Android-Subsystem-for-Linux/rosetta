//! 独立 Rust protocol 队列与亲和门铃 API 验证；手工 producer 不代替原 Go peer 互通。
mod affine;
mod claims;
mod completion;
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
        protocol::{DispatchQueue, Thread as ProtocolThread},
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

const PAGE: u64 = GUEST_PAGE_SIZE;
const STRIDE: u64 = CONTEXT_SLOT_STRIDE;
const COUNT: u32 = MAX_CONTEXT_SLOTS;
const Q_BYTES: u64 = DISPATCH_QUEUE_BYTES;
const Q_STRIDE: u64 = DISPATCH_QUEUE_BYTES.next_multiple_of(PROTOCOL_ALIGN);
const CTX_BYTES: u64 = CONTEXT_SLOTS_BYTES;
const TOTAL: u64 = Q_STRIDE + CTX_BYTES;
const STUB: u64 = STUB_START;
const Q_LOGICAL: u64 = STUB;
const CTX_LOGICAL: u64 = STUB + Q_STRIDE;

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
