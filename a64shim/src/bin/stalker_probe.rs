//! 在 arm64 设备上验证 Rust/Gum 对原始 SVC 的拦截和寄存器写回。

use std::{
    cell::UnsafeCell,
    sync::atomic::{AtomicPtr, AtomicU64, Ordering},
};

use a64shim::{
    RosettaStalker, RosettaSyscallFrame, rosetta_stalker_activate_current,
    rosetta_stalker_deactivate_current, rosetta_stalker_follow_current, rosetta_stalker_free_probe,
    rosetta_stalker_get_guest_tls, rosetta_stalker_new_probe, rosetta_stalker_prepare_resume,
    rosetta_stalker_register_code, rosetta_stalker_set_exit_stack, rosetta_stalker_set_exit_target,
    rosetta_stalker_set_guest_tls, rosetta_stalker_unfollow_current,
};

static SEEN_PC: AtomicU64 = AtomicU64::new(0);
static SEEN_COUNT: AtomicU64 = AtomicU64::new(0);
static TARGET_PC: AtomicU64 = AtomicU64::new(0);
static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STALKER: AtomicPtr<RosettaStalker> = AtomicPtr::new(core::ptr::null_mut());
static GUEST_SP: AtomicU64 = AtomicU64::new(0);
static GUEST_LR: AtomicU64 = AtomicU64::new(0);
static REG_SVC_PC: AtomicU64 = AtomicU64::new(0);
static TARGET_SVC_PC: AtomicU64 = AtomicU64::new(0);
static RESTORED_X17_OBSERVED: AtomicU64 = AtomicU64::new(0);
static RESTORED_X19_OBSERVED: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct Resume {
    pc: u64,
    sp: u64,
    lr: u64,
    x19: u64,
    nzcv: u64,
    q0: [u8; 16],
    fpsr: u64,
    fpcr: u64,
}

thread_local! {
    static RESUME: UnsafeCell<Resume> = const { UnsafeCell::new(Resume { pc: 0, sp: 0, lr: 0, x19: 0, nzcv: 0, q0: [0; 16], fpsr: 0, fpcr: 0 }) };
}

#[unsafe(naked)]
unsafe extern "C" fn guest_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_branch_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "mov x0, #1", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_target() -> u64 {
    core::arch::naked_asm!("mov x0, #456", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_target_svc() -> u64 {
    core::arch::naked_asm!("mov x8, #172", "svc #0", "ret");
}

#[unsafe(naked)]
unsafe extern "C" fn guest_target_x17() -> u64 {
    core::arch::naked_asm!(
        "cset x0, eq",
        "add x0, x0, x17",
        "add x0, x0, x19",
        "fmov x11, d0",
        "add x0, x0, x11",
        "mrs x11, fpcr",
        "add x0, x0, x11",
        "mrs x11, fpsr",
        "ubfx x11, x11, #27, #1",
        "add x0, x0, x11",
        "ret",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_reg_svc() -> u64 {
    core::arch::naked_asm!(
        "str x19, [sp, #-16]!",
        "mov x19, #0x11",
        "mov x17, #0x10",
        "mov x8, #172",
        "svc #0",
        "add x0, x17, x19",
        "ldr x19, [sp], #16",
        "ret",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_tls_read() -> u64 {
    core::arch::naked_asm!(
        "stp x19, x30, [sp, #-16]!",
        "mrs x19, tpidr_el0",
        "mov x0, x19",
        "ldp x19, x30, [sp], #16",
        "ret",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_tls_write() -> u64 {
    core::arch::naked_asm!(
        "mov x5, #0x456",
        "msr tpidr_el0, x5",
        "mrs x0, tpidr_el0",
        "ret",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn guest_tls_zero() -> u64 {
    core::arch::naked_asm!(
        "msr tpidr_el0, xzr",
        "mrs xzr, tpidr_el0",
        "mrs x0, tpidr_el0",
        "ret",
    );
}

#[unsafe(naked)]
unsafe extern "C" fn exit_trampoline() -> u64 {
    core::arch::naked_asm!(
        "mov sp, x19",
        "bl {dispatch}",
        "mov x16, x0",
        "ldr x17, [x16]",
        "ldr x9, [x16, #8]",
        "ldr x30, [x16, #16]",
        "ldr x19, [x16, #24]",
        "ldur q0, [x16, #40]",
        "ldr x10, [x16, #56]",
        "msr fpsr, x10",
        "ldr x10, [x16, #64]",
        "msr fpcr, x10",
        "ldr x10, [x16, #32]",
        "msr nzcv, x10",
        "mov sp, x9",
        "br x17",
        dispatch = sym native_dispatch_frame,
    );
}

#[inline(never)]
extern "C" fn native_dispatch_frame() -> *const Resume {
    let first = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) == 0;
    let target = if first {
        guest_target_svc as *const () as usize as u64
    } else {
        guest_target_x17 as *const () as usize as u64
    };
    let restored_x17 = if first { 0x66 } else { 0x77 };
    let stalker = ACTIVE_STALKER.load(Ordering::Acquire);
    unsafe { rosetta_stalker_deactivate_current(stalker) };
    assert_eq!(
        unsafe { rosetta_stalker_prepare_resume(stalker, target, restored_x17) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_activate_current(stalker, target) },
        0
    );
    RESUME.with(|cell| {
        let resume = unsafe { &mut *cell.get() };
        *resume = Resume {
            pc: target,
            sp: GUEST_SP.load(Ordering::Relaxed),
            lr: GUEST_LR.load(Ordering::Relaxed),
            x19: 0xaa,
            nzcv: 0x4000_0000,
            q0: {
                let mut q = [0u8; 16];
                q[0] = 0x55;
                q
            },
            fpsr: 1 << 27,
            fpcr: 1 << 22,
        };
        cell.get()
    })
}

unsafe extern "C" fn on_syscall(frame: *mut RosettaSyscallFrame, _user: *mut core::ffi::c_void) {
    let frame = unsafe { &mut *frame };
    if frame.x[8] == 172 {
        SEEN_PC.store(frame.pc, Ordering::Relaxed);
        SEEN_COUNT.fetch_add(1, Ordering::Relaxed);
        GUEST_SP.store(frame.sp, Ordering::Relaxed);
        GUEST_LR.store(frame.x[30], Ordering::Relaxed);
        if frame.pc == TARGET_SVC_PC.load(Ordering::Relaxed) {
            RESTORED_X17_OBSERVED.store(frame.x[17], Ordering::Relaxed);
            RESTORED_X19_OBSERVED.store(frame.x[19], Ordering::Relaxed);
        }
        if frame.pc == REG_SVC_PC.load(Ordering::Relaxed) {
            frame.x[17] = 0x22;
            frame.x[19] = 0x33;
        } else {
            frame.x[0] = 123;
        }
        let target = TARGET_PC.load(Ordering::Relaxed);
        if target != 0 {
            frame.pc = target;
        }
    }
}

fn main() {
    let first = rosetta_stalker_new_probe(Some(on_syscall), core::ptr::null_mut());
    assert!(!first.is_null());
    let start = guest_svc as *const () as usize as u64;
    assert_eq!(
        unsafe { rosetta_stalker_register_code(first, start, 12) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_follow_current(first) }, 0);
    let result = unsafe { guest_svc() };
    unsafe { rosetta_stalker_unfollow_current(first) };
    unsafe { rosetta_stalker_free_probe(first) };

    let second = rosetta_stalker_new_probe(Some(on_syscall), core::ptr::null_mut());
    assert!(!second.is_null());
    let branch_start = guest_branch_svc as *const () as usize as u64;
    let target_start = guest_target as *const () as usize as u64;
    assert_eq!(
        unsafe { rosetta_stalker_register_code(second, branch_start, 16) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(second, target_start, 8) },
        0
    );
    TARGET_PC.store(target_start, Ordering::Relaxed);
    assert_eq!(
        unsafe { rosetta_stalker_set_exit_target(second, target_start) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_follow_current(second) }, 0);
    let branch_result = unsafe { guest_branch_svc() };
    unsafe { rosetta_stalker_unfollow_current(second) };
    let pc = SEEN_PC.load(Ordering::Relaxed);
    let count = SEEN_COUNT.load(Ordering::Relaxed);
    unsafe { rosetta_stalker_free_probe(second) };
    println!("result={result} branch={branch_result} count={count} pc={pc:x}");
    assert_eq!((result, count), (123, 2));
    assert_eq!(branch_result, 456);

    TARGET_PC.store(0, Ordering::Relaxed);
    let third = rosetta_stalker_new_probe(Some(on_syscall), core::ptr::null_mut());
    assert!(!third.is_null());
    let target_svc = guest_target_svc as *const () as usize as u64;
    let target_x17 = guest_target_x17 as *const () as usize as u64;
    TARGET_SVC_PC.store(target_svc + 4, Ordering::Relaxed);
    assert_eq!(
        unsafe { rosetta_stalker_register_code(third, branch_start, 16) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(third, target_svc, 12) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_register_code(third, target_x17, 8) },
        0
    );
    let mut native_stack = vec![0u8; 64 * 1024].into_boxed_slice();
    let stack_top = ((native_stack.as_mut_ptr() as usize + native_stack.len()) & !15) as u64;
    assert_eq!(
        unsafe { rosetta_stalker_set_exit_stack(third, stack_top) },
        0
    );
    assert_eq!(
        unsafe { rosetta_stalker_set_exit_target(third, exit_trampoline as *const () as u64) },
        0
    );
    ACTIVE_STALKER.store(third, Ordering::Release);
    assert_eq!(unsafe { rosetta_stalker_follow_current(third) }, 0);
    let _ = unsafe { guest_target_x17() }; // 缓存目标块后再请求新 x17。
    let resumed = unsafe { guest_branch_svc() };
    unsafe { core::arch::asm!("msr fpcr, xzr", "msr fpsr, xzr") };
    unsafe { rosetta_stalker_unfollow_current(third) };
    println!(
        "resumed={resumed} dispatch={} seen={}",
        DISPATCH_COUNT.load(Ordering::Relaxed),
        SEEN_COUNT.load(Ordering::Relaxed)
    );
    assert_eq!(resumed, 0x77 + 0xaa + 1 + 0x55 + (1 << 22) + 1);
    assert_eq!(DISPATCH_COUNT.load(Ordering::Relaxed), 2);
    assert_eq!(SEEN_COUNT.load(Ordering::Relaxed), 4);
    assert_eq!(RESTORED_X17_OBSERVED.load(Ordering::Relaxed), 0x66);
    assert_eq!(RESTORED_X19_OBSERVED.load(Ordering::Relaxed), 0xaa);
    ACTIVE_STALKER.store(core::ptr::null_mut(), Ordering::Release);
    unsafe { rosetta_stalker_free_probe(third) };

    let fourth = rosetta_stalker_new_probe(Some(on_syscall), core::ptr::null_mut());
    assert!(!fourth.is_null());
    let reg_start = guest_reg_svc as *const () as u64;
    REG_SVC_PC.store(reg_start + 16, Ordering::Relaxed);
    assert_eq!(
        unsafe { rosetta_stalker_register_code(fourth, reg_start, 32) },
        0
    );
    assert_eq!(unsafe { rosetta_stalker_follow_current(fourth) }, 0);
    let reg_result = unsafe { guest_reg_svc() };
    unsafe { rosetta_stalker_unfollow_current(fourth) };
    println!("reg_writeback={reg_result:#x}");
    assert_eq!(reg_result, 0x33, "当前 Gum callout 写回 x17，但不写回 x19");
    unsafe { rosetta_stalker_free_probe(fourth) };

    let fifth = rosetta_stalker_new_probe(Some(on_syscall), core::ptr::null_mut());
    assert!(!fifth.is_null());
    for (start, len) in [
        (guest_tls_read as *const () as u64, 20),
        (guest_tls_write as *const () as u64, 16),
        (guest_tls_zero as *const () as u64, 16),
    ] {
        assert_eq!(
            unsafe { rosetta_stalker_register_code(fifth, start, len) },
            0
        );
    }
    assert_eq!(unsafe { rosetta_stalker_set_guest_tls(fifth, 0x123) }, 0);
    let host_tls_before: u64;
    unsafe { core::arch::asm!("mrs {}, tpidr_el0", out(reg) host_tls_before) };
    assert_eq!(unsafe { rosetta_stalker_follow_current(fifth) }, 0);
    let tls_read = unsafe { guest_tls_read() };
    let tls_written = unsafe { guest_tls_write() };
    let tls_zeroed = unsafe { guest_tls_zero() };
    unsafe { rosetta_stalker_unfollow_current(fifth) };
    let host_tls_after: u64;
    unsafe { core::arch::asm!("mrs {}, tpidr_el0", out(reg) host_tls_after) };
    let mut virtual_tls = u64::MAX;
    assert_eq!(
        unsafe { rosetta_stalker_get_guest_tls(fifth, &mut virtual_tls) },
        0
    );
    unsafe { rosetta_stalker_free_probe(fifth) };
    println!(
        "tls={tls_read:#x},{tls_written:#x},{tls_zeroed:#x}; host_tls_unchanged={}",
        host_tls_before == host_tls_after
    );
    assert_eq!(
        (tls_read, tls_written, tls_zeroed, virtual_tls),
        (0x123, 0x456, 0, 0)
    );
    assert_eq!(host_tls_before, host_tls_after);
    // 本探针的 resume 测试刻意把客体 x19 置成 0xaa 并带回主线程:
    // Rust main 的被调用者保存寄存器自此持有客体值,main 收尾阶段
    // 再用到该槽位(如 native_stack 的 Box 指针)就会拿到客体污染值,
    // bionic free() 检出标签错误而 abort。断言此刻已全部完成;
    // 生产路径不经由这条探针级 resume 机制(执行线程走 EntryFrame
    // 进出,不携带客体寄存器回 Rust),这里直接收尾,不做无谓析构。
    println!("STALKER_PROBE_PASS");
    std::process::exit(0);
}
