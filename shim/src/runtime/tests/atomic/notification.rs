//! CAS 成功后真实 pipe/SIGCHLD 通知：原始代码单步，不改 text/寄存器/siginfo。
mod child;
mod process;
mod trace;

use super::*;
use crate::runtime::tests::{interrupt::mask, ptrace};
use linux_raw_sys::ptrace as api;
use process::Child;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const HELPER: &str = "runtime::tests::atomic::notification::real_pipe_notice_after_cas_keeps_committed_memory_and_pending";
const CHILD: &str = "SHIM_CAS_NOTICE_CHILD";
const CONTROL: i32 = 198;
const METADATA: i32 = 199;
const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;
const NONE: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_NONE;

#[test]
#[ignore = "requires real HWCAP_ATOMICS; run the CAS device suite explicitly"]
fn real_pipe_notice_after_cas_keeps_committed_memory_and_pending() {
    if let Ok(case) = std::env::var(CHILD) {
        child::run(case.parse().unwrap());
    }
    Fixture::require_lse();
    for variant in 0..2 {
        trace::run(variant);
    }
}
