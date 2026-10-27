//! 暂定 ISA gate；x64 Linux ABI 转换归 syscall，指令翻译只属于 shim。
use super::syscall;
use crate::abi::{X64RT_ENTER_HLT, X64RT_RESUME_HLT, X64rtControl};

pub fn enter(control: &mut X64rtControl) -> ! {
    // SAFETY: 控制块在run的栈帧/堆中保持存活；只有shim识别此内部gate，原生执行会按ISA故障终止。
    unsafe {
        core::arch::asm!(
            "hlt #{immediate}",
            immediate = const X64RT_ENTER_HLT,
            in("x0") control,
            options(noreturn)
        );
    }
}

pub extern "C" fn syscall_gate(control: &mut X64rtControl) -> ! {
    syscall::dispatch(control);
    resume(control)
}

pub extern "C" fn fault_gate(control: &mut X64rtControl) -> ! {
    // Sentry完成缺页处理后回到这里；恢复点仍是原x64指令。
    resume(control)
}

fn resume(control: &mut X64rtControl) -> ! {
    // SAFETY: 与enter相同；A64 dispatcher把结果写回控制块后恢复x64。
    unsafe {
        core::arch::asm!(
            "hlt #{immediate}",
            immediate = const X64RT_RESUME_HLT,
            in("x0") control,
            options(noreturn)
        );
    }
}
