//! 出口查表与目标入口的真 pipe 通知；ptrace 只读现场、不改代码。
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
#[ignore = "出口查表/目标入口逐 PC 真 pipe 通知诊断: bash shim/tools/device-tests.sh SERIAL REPORT MASK native::control --ignored"]
fn every_reachable_exit_lookup_and_target_entry_pc_handles_a_real_pipe_notice() {
    let (mut captured, mut unreached) = (0, 0);
    for case in Case::all() {
        if trace::run(case) {
            captured += 1;
        } else {
            unreached += 1;
        }
    }
    // 命中与晚发布各 3 个出口字、目标入口 1 字；未命中在 CBZ 处离开，BR 不可达。
    assert!(captured >= 9 && unreached <= 1);
    eprintln!(
        "native exit lookup real notification: captured={captured}, unreached={unreached}; no register/siginfo/text writes"
    );
}
