//! 独立原生 asm 参考；故障操作只在重新执行的子进程中运行。

use super::*;
use std::{
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

pub(super) fn geometry() -> (u64, u64) {
    let (ctr, dczid): (u64, u64);
    unsafe {
        core::arch::asm!("mrs {value}, ctr_el0", value=out(reg)ctr, options(nomem,nostack,preserves_flags));
        core::arch::asm!("mrs {value}, dczid_el0", value=out(reg)dczid, options(nomem,nostack,preserves_flags));
    }
    (ctr, dczid)
}

pub(super) unsafe fn operation(kind: CacheOp, address: u64) {
    unsafe {
        match kind {
            CacheOp::CleanToPou => {
                core::arch::asm!("dc cvau, {address}", address=in(reg)address, options(nostack,preserves_flags))
            }
            CacheOp::CleanToPoc => {
                core::arch::asm!("dc cvac, {address}", address=in(reg)address, options(nostack,preserves_flags))
            }
            CacheOp::CleanInvalidateToPoc => {
                core::arch::asm!("dc civac, {address}", address=in(reg)address, options(nostack,preserves_flags))
            }
            CacheOp::Zero => {
                core::arch::asm!("dc zva, {address}", address=in(reg)address, options(nostack,preserves_flags))
            }
            CacheOp::InvalidateInstruction => {
                core::arch::asm!("ic ivau, {address}", address=in(reg)address, options(nostack,preserves_flags))
            }
        }
    }
}

pub(super) fn child(test: &str, case: &str) -> Output {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads=1", "--nocapture"])
        .env("SHIM_CACHE_CHILD", case)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "native cache deadline: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let output = child.wait_with_output().unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    output
}

pub(super) fn require_support() {
    let output = child(
        "runtime::tests::cache::native::el0_operations_execute_natively",
        "support",
    );
    assert_eq!(
        output.status.code(),
        Some(73),
        "native cache instructions unavailable: {:?}; {}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn el0_operations_execute_natively() {
    if std::env::var("SHIM_CACHE_CHILD").as_deref() != Ok("support") {
        require_support();
        return;
    }
    let window = window();
    initialize(&window);
    let (ctr, dczid) = geometry();
    let zva = 4usize << (dczid & 15);
    let data_line = 4usize << ((ctr >> 16) & 15);
    let instruction_line = 4usize << (ctr & 15);
    eprintln!(
        "native cache CTR={ctr:#x} DCZID={dczid:#x} Dline={data_line} Iline={instruction_line} ZVA={zva}"
    );
    assert_eq!(dczid & 16, 0, "native DC ZVA is prohibited");
    assert!(
        zva <= 2048 && data_line <= window.page_size() && instruction_line <= window.page_size()
    );
    for (_, kind) in CASES {
        eprintln!("native EL0 operation: {kind:?}");
        unsafe { operation(kind, window.base() + window.page_size() as u64 + 7) };
    }
    unsafe {
        core::arch::asm!(
            "dsb ish",
            "dmb ish",
            "isb",
            options(nostack, preserves_flags)
        );
    }
    eprintln!("native EL0 DC CVAU/CVAC/CIVAC/ZVA, IC IVAU and barriers completed");
    unsafe { libc::_exit(73) }
}
