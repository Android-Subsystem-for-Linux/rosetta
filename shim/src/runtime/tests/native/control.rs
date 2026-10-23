//! 原始 ELF helper/目标 prefix 的真 pipe 通知；ptrace 只读现场、不改代码。
mod case;
mod child;
mod process;
mod program;
mod suite;
mod trace;
mod wire;

use super::*;
use crate::runtime::tests::{interrupt::mask, ptrace};
use case::{Case, Mode, Segment};
use linux_raw_sys::ptrace as api;
use process::Process;
use program::Program;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const HELPER: &str =
    "runtime::tests::native::control::real_pipe_notice_preserves_helper_handoff_and_pending";
const CHILD: &str = "SHIM_NATIVE_CHAIN_CONTROL_CHILD";
const PARENT: &str = "SHIM_NATIVE_CHAIN_CONTROL_PARENT";
const CONTROL: i32 = 198;
const METADATA: i32 = 199;
const PREP: u32 = abi::SYSMSG__THREAD_STATE_PREP;
const NONE: u32 = abi::SYSMSG__THREAD_STATE_NONE;

#[test]
fn real_pipe_notice_preserves_helper_handoff_and_pending() {
    if let Ok(value) = std::env::var(CHILD) {
        child::run(Case::parse(&value));
    }
    for case in Case::smoke() {
        assert!(
            trace::run(case),
            "smoke PC must be genuinely reached: {case:?}"
        );
    }
}

#[test]
#[ignore = "original helper/compare/prefix every-PC real pipe diagnostic; not performance timing"]
fn every_reachable_native_dispatch_and_target_prefix_pc_handles_a_real_pipe_notice() {
    let (mut captured, mut unreached) = (0, 0);
    for case in Case::all() {
        if trace::run(case) {
            captured += 1;
        } else {
            unreached += 1;
        }
    }
    assert!(captured > 100);
    eprintln!(
        "native dispatch real notification: captured={captured}, unreached={unreached}; original ELF only, no register/siginfo/text writes"
    );
}
