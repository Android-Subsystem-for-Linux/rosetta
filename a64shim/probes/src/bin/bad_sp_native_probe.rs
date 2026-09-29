//! 对照：Linux arm64 的原生 svc 能否在 SP 下方是保护页时成功。

use std::alloc::{Layout, alloc_zeroed};

use a64shim::{context_restore, probe_abi::thread_context};

#[unsafe(naked)]
unsafe extern "C" fn syscall_then_exit() -> ! {
    core::arch::naked_asm!(
        "mov x8, #172", // getpid
        "svc #0",
        "mov x0, #0",
        "mov x8, #94", // exit_group
        "svc #0",
        "brk #0",
    );
}

fn main() {
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize };
    let stack = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            page * 2,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(stack, libc::MAP_FAILED);
    assert_eq!(unsafe { libc::mprotect(stack, page, libc::PROT_NONE) }, 0);
    let layout = Layout::from_size_align(4096, 4096).unwrap();
    let frame = unsafe { alloc_zeroed(layout) }.cast::<thread_context>();
    assert!(!frame.is_null());
    context_restore::install(44, frame.cast(), 4096).unwrap();
    let _alt = context_restore::AltStack::new().unwrap();
    unsafe {
        (*frame).ptregs.pc = syscall_then_exit as *const () as u64;
        (*frame).ptregs.sp = stack as u64 + page as u64;
        context_restore::enter(frame.cast()).unwrap();
    }
    panic!("原生 svc 未执行 exit_group");
}
