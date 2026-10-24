//! CAS 成功后真实 pipe/SIGCHLD 通知：硬件断点定位，不改 text/通用寄存器/siginfo。
mod child;

use super::*;
use crate::runtime::tests::{interrupt::mask, notice};
use std::sync::atomic::{AtomicU32, Ordering};

const PREP: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_PREP;

#[test]
#[ignore = "Android LSE: bash shim/tools/device-tests.sh SERIAL REPORT MASK atomic::notification --ignored"]
fn real_pipe_notice_after_cas_keeps_committed_memory_and_pending() {
    if let Some(case) = notice::child_case() {
        child::run(case.parse().unwrap());
    }
    Fixture::require_lse();
    for variant in 0..2 {
        notice::run(
            module_path!(),
            "real_pipe_notice_after_cas_keeps_committed_memory_and_pending",
            &variant.to_string(),
        );
    }
}
