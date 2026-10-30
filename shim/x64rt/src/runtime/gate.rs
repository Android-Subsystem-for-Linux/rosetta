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
    let next = syscall::dispatch(control);
    control.syscall_active = 0;
    if control.fault.pending != 0 {
        deliver(control, control.fault.oldmask);
    }
    if let Some(next) = next {
        // SAFETY: clone/vfork 只在当前子进程返回时交出其独立存活控制块。
        unsafe { resume(&mut *next) }
    }
    resume(control)
}

pub extern "C" fn fault_gate(control: &mut X64rtControl) -> ! {
    // Sentry 已处理原始故障且没有进入原生信号 handler；合法映射重试原指令。
    control.fault.pending = 0;
    resume(control)
}

pub extern "C" fn signal_gate(signal: i32, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    let oldmask = native_signal_mask(context);
    let control = super::current_control();
    if control.is_null() {
        eprintln!("x64rt: native signal without a thread control block");
        std::process::exit(127);
    }
    // SAFETY: Rosetta::run 在当前线程持有控制块；handler 只在同一线程的 native gate 中使用它。
    let control = unsafe { &mut *control };
    if control.fault.pending == 0 {
        control.fault.info = [0; 128];
        control.fault.info[..4].copy_from_slice(&signal.to_ne_bytes());
        if !info.is_null() {
            // SAFETY: Sentry 按原生 sigaction 交付完整128字节 siginfo。
            control.fault.info = unsafe { info.cast::<[u8; 128]>().read() };
        }
        control.fault.trap_number = 0;
        control.fault.error_code = 0;
        control.fault.pending = 1;
    }
    if control.syscall_active != 0 {
        control.fault.oldmask = oldmask;
        return;
    }
    deliver(control, oldmask)
}

fn deliver(control: &mut X64rtControl, oldmask: u64) -> ! {
    if let Err(error) = super::signal::deliver_fault(control, oldmask) {
        eprintln!("x64rt: failed to deliver guest signal: {error}");
        std::process::exit(127);
    }
    resume(control)
}

fn native_signal_mask(context: *mut libc::c_void) -> u64 {
    if context.is_null() {
        return 0;
    }
    let mut bytes = [0; 8];
    // SAFETY: Sentry 按原生 sigaction 提供有效 ucontext；只读取交付前的 sigmask 前8字节。
    unsafe {
        let native = &*context.cast::<libc::ucontext_t>();
        core::ptr::copy_nonoverlapping(
            &raw const native.uc_sigmask as *const u8,
            bytes.as_mut_ptr(),
            bytes.len(),
        );
    }
    u64::from_ne_bytes(bytes)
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
