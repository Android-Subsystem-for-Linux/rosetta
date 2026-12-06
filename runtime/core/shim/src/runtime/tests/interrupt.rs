//! 原始 Runtime text 的逐 PC 真 pipe 中断；不复制或改写 trampoline。
//! 独立原生诊断按现有支持面核现场，不冒充完整 Hosted/x64 或性能验收。
use super::*;
use std::{
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

mod case;
mod child;
pub(super) mod mask;
mod process;
mod trace;
mod wire;

use case::{Case, Mode, Segment};
use process::Process;
use trace::Outcome;

const HELPER: &str =
    "runtime::tests::interrupt::native_pipe_interrupt_smoke_keeps_state_and_pending";
const CHILD: &str = "SHIM_NATIVE_INTERRUPT_CHILD";
const CONTROL: i32 = 198;
const METADATA: i32 = 199;
const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;
const NONE: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_NONE;

#[test]
fn native_pipe_interrupt_smoke_keeps_state_and_pending() {
    if let Ok(value) = std::env::var(CHILD) {
        child::run(Case::parse(&value));
    }
    let mut counts = [0; 2];
    for case in Case::smoke() {
        match trace::run(case) {
            Outcome::Captured => counts[0] += 1,
            Outcome::Unreached => counts[1] += 1,
        }
    }
    assert!(
        counts[0] >= 8,
        "representative real entry/leave/loop PCs must run"
    );
    eprintln!(
        "native interrupt smoke captured={} unreached={}",
        counts[0], counts[1]
    );
}

#[test]
#[ignore = "explicit native entry/leave every-PC ptrace diagnostic; not a performance or Hosted test"]
fn every_reachable_runtime_transition_pc_preserves_supported_state() {
    let mut captured = 0;
    let mut unreached = 0;
    for case in Case::all() {
        match trace::run(case) {
            Outcome::Captured => captured += 1,
            Outcome::Unreached => unreached += 1,
        }
    }
    assert!(captured > 100);
    eprintln!(
        "native interrupt transitions captured={captured} unreached={unreached}; unreached PCs are not passes"
    );
}

#[test]
#[ignore = "requires FEAT_DIT; original DIT prefix/leave every-PC plus common boundaries and artifact loop"]
fn dit_native_pipe_interrupt_preserves_host_guest_state() {
    Case::require_host_dit();
    let cases = Case::dit_smoke();
    let mut counts = [0; 2];
    for &case in &cases {
        match trace::run(case) {
            Outcome::Captured => counts[0] += 1,
            Outcome::Unreached => {
                counts[1] += 1;
                assert_eq!(
                    case.segment,
                    Segment::DitLeave,
                    "{} linear DIT prefix/common boundary/loop must be reached",
                    case.key()
                );
            }
        }
    }
    assert!(counts[0] > 100, "real DIT transition PCs must run");
    eprintln!(
        "native DIT interrupt smoke captured={} unreached={} cases={}; host_guest_combinations=4; adapter_every_pc=false",
        counts[0],
        counts[1],
        cases.len()
    );
}
