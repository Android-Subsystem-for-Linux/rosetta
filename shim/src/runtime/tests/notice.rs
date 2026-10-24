//! 硬件执行断点定位真实通知；仅设置并恢复调试槽，不改通用寄存器或代码。
mod process;
mod wait;

use super::ptrace;
use linux_raw_sys::ptrace as api;
use process::Child;
use std::{
    fs::File,
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::AtomicU32,
};

const CASE: &str = "SHIM_NOTICE_CASE";
const PARENT: &str = "SHIM_NOTICE_PARENT";
const CONTROL: i32 = 198;
const METADATA: i32 = 199;
const NONE: u32 = crate::runtime::abi::SYSMSG__THREAD_STATE_NONE;

pub(super) fn child_case() -> Option<String> {
    std::env::var(CASE).ok()
}

pub(super) fn run(module: &str, function: &str, case: &str) {
    let module = module.split_once("::").unwrap().1;
    let mut child = Child::new(&format!("{module}::{function}"), case);
    let [_, tid, target, message] = child.metadata();
    let tid = i32::try_from(tid).unwrap();
    assert_eq!(child.wait_stop(), libc::SIGSTOP);
    ptrace::request(
        api::PTRACE_SETOPTIONS,
        tid,
        0,
        api::PTRACE_O_EXITKILL as usize,
    )
    .unwrap();
    let original = ptrace::breakpoint_state(tid).unwrap();
    let mut armed = original;
    armed.dbg_regs[0].addr = target;
    // Linux arm64 encode_ctrl_reg: four byte lanes, execute, EL0, enabled.
    armed.dbg_regs[0].ctrl = (0xf << 5) | (2 << 1) | 1;
    ptrace::set_breakpoint_slot(tid, &armed).unwrap();
    ptrace::request(api::PTRACE_CONT, tid, 0, 0).unwrap();
    assert_eq!(child.wait_stop(), libc::SIGTRAP);
    let breakpoint = ptrace::signal_info(tid).unwrap();
    assert_eq!(
        breakpoint.si_code,
        linux_raw_sys::general::TRAP_HWBKPT as i32
    );
    let stopped = ptrace::registers(tid).unwrap();
    assert_eq!(stopped.pc, target);
    ptrace::set_breakpoint_slot(tid, &original).unwrap();
    let restored = ptrace::breakpoint_state(tid).unwrap();
    assert_eq!(restored.dbg_regs[0].addr, original.dbg_regs[0].addr);
    if original.dbg_regs[0].ctrl & 1 == 0 {
        // Linux retains a created perf event's len/type while disabling it.
        assert_eq!(restored.dbg_regs[0].ctrl & 1, 0);
    } else {
        assert_eq!(restored.dbg_regs[0].ctrl, original.dbg_regs[0].ctrl);
    }
    let unchanged = ptrace::registers(tid).unwrap();
    assert_eq!(
        (unchanged.regs, unchanged.sp, unchanged.pc, unchanged.pstate),
        (stopped.regs, stopped.sp, stopped.pc, stopped.pstate)
    );
    child.trace.push_str(&format!(
        "hardware-breakpoint target={target:#x} code={} info={:#x} original_ctrl={:#x} restored_ctrl={:#x}\n",
        breakpoint.si_code, original.dbg_info, original.dbg_regs[0].ctrl, restored.dbg_regs[0].ctrl
    ));
    assert_eq!(ptrace::message(tid, message).unwrap(), NONE);
    let byte = [1u8];
    // SAFETY: The owned write FD is valid and byte is readable for this call.
    assert_eq!(
        unsafe { libc::write(child.writer.as_raw_fd(), byte.as_ptr().cast(), 1) },
        1
    );
    ptrace::request(api::PTRACE_CONT, tid, 0, 0).unwrap();
    assert_eq!(child.wait_stop(), libc::SIGCHLD);
    let delivered = ptrace::registers(tid).unwrap();
    let info = ptrace::signal_info(tid).unwrap();
    assert_eq!(
        delivered.pc, target,
        "notice delivery moved the selected native PC"
    );
    assert_eq!(
        (info.si_signo, info.si_code),
        (libc::SIGCHLD, libc::SI_SIGIO)
    );
    assert_eq!(ptrace::message(tid, message).unwrap(), NONE);
    child.trace.push_str(&format!(
        "target={target:#x} delivered={delivered:?} signal={} code={} msg=None\n",
        info.si_signo, info.si_code
    ));
    ptrace::request(api::PTRACE_CONT, tid, 0, libc::SIGCHLD as usize).unwrap();
    child.finish();
    child.capture(module, function, case);
}

pub(super) fn child_io() -> (OwnedFd, File) {
    let parent: i32 = std::env::var(PARENT).unwrap().parse().unwrap();
    // SAFETY: PR_SET_PDEATHSIG takes this scalar signal value and no pointer.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
        0
    );
    // SAFETY: getppid has no preconditions.
    assert_eq!(unsafe { libc::getppid() }, parent);
    // SAFETY: The parent passes these distinct FDs solely to this child.
    let (receiver, output) =
        unsafe { (OwnedFd::from_raw_fd(CONTROL), File::from_raw_fd(METADATA)) };
    rustix::io::fcntl_setfd(&receiver, rustix::io::FdFlags::CLOEXEC).unwrap();
    (receiver, output)
}

pub(super) fn stop(output: &mut File, target: u64, message: &AtomicU32) {
    // SAFETY: gettid has no pointer arguments or preconditions.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    writeln!(
        output,
        "{} {tid} {target} {}",
        std::process::id(),
        message as *const _ as usize
    )
    .unwrap();
    output.flush().unwrap();
    ptrace::request(api::PTRACE_TRACEME, 0, 0, 0).unwrap();
    // SAFETY: This process owns tid and SIGSTOP is a valid signal.
    assert_eq!(
        unsafe { libc::syscall(libc::SYS_tgkill, std::process::id(), tid, libc::SIGSTOP) },
        0
    );
}

pub(super) fn finish(detail: &str) -> ! {
    eprintln!("{detail}");
    // SAFETY: This is the dedicated child after all assertions and explicit teardown.
    unsafe { libc::_exit(73) }
}
