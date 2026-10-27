//! 暂定 ISA gate 与 x64 Linux syscall ABI 转换；不包含指令翻译。
use crate::abi::{
    X64RT_ENTER_HLT, X64RT_RAX, X64RT_RDI, X64RT_RDX, X64RT_RESUME_HLT, X64RT_RSI, X64rtControl,
};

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
    let number = control.x64.gpr[X64RT_RAX] as u32;
    match number {
        1 => {
            let result = unsafe {
                libc::syscall(
                    libc::SYS_write,
                    control.x64.gpr[X64RT_RDI],
                    control.x64.gpr[X64RT_RSI],
                    control.x64.gpr[X64RT_RDX],
                )
            };
            control.x64.gpr[X64RT_RAX] = linux_result(result);
        }
        60 | 231 => unsafe {
            libc::syscall(libc::SYS_exit_group, control.x64.gpr[X64RT_RDI]);
            libc::abort();
        },
        _ => control.x64.gpr[X64RT_RAX] = (-libc::ENOSYS) as u64,
    }
    resume(control)
}

pub extern "C" fn fault_gate(control: &mut X64rtControl) -> ! {
    // Sentry完成缺页处理后回到这里；恢复点仍是原x64指令。
    resume(control)
}

fn linux_result(result: libc::c_long) -> u64 {
    if result == -1 {
        // SAFETY: 当前A64 guest线程的libc已初始化errno；只在本syscall失败时读取。
        (-unsafe { *libc::__errno_location() }) as u64
    } else {
        result as u64
    }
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
