//! 使用真实内核信号帧验证完整寄存器恢复路径。

use a64shim::context_restore::{AltStack, enter, install, probe_set_regs};
use core::arch::asm;
use std::alloc::{Layout, alloc_zeroed};

#[unsafe(naked)]
unsafe extern "C" fn guest_target() -> u64 {
    core::arch::naked_asm!(
        "b.eq 2f",
        "mov x0, #0",
        "ret",
        "2:",
        "add x0, x16, x17",
        "add x0, x0, x19",
        "umov x9, v0.d[0]",
        "add x0, x0, x9",
        "ret",
    );
}

extern "C" fn guest_done(result: u64) -> ! {
    println!("restored_result={result}");
    std::process::exit(if result == 0xaa { 0 } else { 1 });
}

fn main() {
    let layout = Layout::from_size_align(4096, 4096).unwrap();
    let context = unsafe { alloc_zeroed(layout) };
    assert!(!context.is_null());
    let _altstack = AltStack::new().expect("worker altstack");
    install(45, context.cast(), 4096).expect("install restore signal");
    let mut sp: u64;
    let mut pstate: u64;
    unsafe {
        asm!("mov {value}, sp", value = out(reg) sp, options(nomem, preserves_flags));
        asm!("mrs {value}, nzcv", value = out(reg) pstate, options(nomem, nostack));
        probe_set_regs(
            context.cast(),
            guest_target as *const () as u64,
            sp & !15,
            guest_done as *const () as u64,
            pstate | (1 << 30),
        );
        enter(context.cast()).expect("signal switched execution");
    }
    panic!("restore signal did not switch execution");
}
