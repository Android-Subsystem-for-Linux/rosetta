#![no_std]

pub mod ffi {
    #![allow(
        dead_code,
        non_camel_case_types,
        non_snake_case,
        non_upper_case_globals,
        clippy::all
    )]
    include!(concat!(env!("OUT_DIR"), "/wine_imports.rs"));
}

#[cfg(target_os = "windows")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    // SAFETY: 无 CRT PE DLL 中不可展开，触发架构陷阱立即中止。
    unsafe {
        core::arch::asm!("brk #0xf000", options(noreturn, nostack));
    }
}
