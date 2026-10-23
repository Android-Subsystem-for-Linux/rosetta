//! 只有 DIT Case 执行原生采样；callback 返回首条指令读 DIT，回 Rust 前恢复 birth。
//! 不经过 C ABI 采样 NZCV；guest 全现场由原有 Case::check 逐项核对。
use super::*;

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".global shim_test_interrupt_dit_host",
    ".hidden shim_test_interrupt_dit_host",
    "shim_test_interrupt_dit_host:",
    "hint #34",
    "stp x19,x20,[sp,#-32]!",
    "stp x21,x30,[sp,#16]",
    "mov x19,x3",
    "mov x21,x0",
    "mrs x20,S3_3_C4_C2_5",
    "msr S3_3_C4_C2_5,x2",
    "mov x0,x1",
    "blr x21",
    "mrs x0,S3_3_C4_C2_5",
    "str x0,[x19]",
    "msr S3_3_C4_C2_5,x20",
    "ldp x21,x30,[sp,#16]",
    "ldp x19,x20,[sp],#32",
    "ret",
);

unsafe extern "C" {
    fn shim_test_interrupt_dit_host(
        callback: unsafe extern "C" fn(*mut libc::c_void),
        argument: *mut libc::c_void,
        host_dit: u64,
        output: *mut u64,
    );
}

struct Call<'a> {
    thread: &'a mut ExecutionThread,
    code: &'a Executable,
    state: &'a mut Frame,
    message: &'a AtomicU32,
    result: Option<io::Result<Stop>>,
}

unsafe extern "C" fn invoke(argument: *mut libc::c_void) {
    // 外层同步持有 Call；回调只保存 Result，不在 extern C 边界断言或格式化。
    let call = unsafe { &mut *argument.cast::<Call<'_>>() };
    call.result = Some(unsafe {
        call.thread
            .execute(call.code, call.state, 0, Some(call.message), None)
    });
}

fn read() -> u64 {
    let value;
    unsafe {
        core::arch::asm!("mrs {},S3_3_C4_C2_5", out(reg) value, options(nomem, nostack, preserves_flags))
    };
    value
}

pub(super) fn execute(
    case: Case,
    thread: &mut ExecutionThread,
    code: &Executable,
    state: &mut Frame,
    message: &AtomicU32,
    label: &str,
) -> Stop {
    let Mode::Dit { host, .. } = case.mode else {
        return unsafe { thread.execute(code, state, 0, Some(message), None) }.unwrap();
    };
    let birth = read();
    let host = if host { case::DIT } else { 0 };
    let mut call = Call {
        thread,
        code,
        state,
        message,
        result: None,
    };
    let mut observed = u64::MAX;
    // thunk 无条件先采样、再恢复 birth；断言发生在恢复后，不污染后续测试。
    unsafe {
        shim_test_interrupt_dit_host(
            invoke,
            std::ptr::from_mut(&mut call).cast(),
            host,
            &mut observed,
        )
    };
    let restored = read();
    let result = call.result.take().expect("DIT callback must store Result");
    case.capture(&format!("{label}.host"), format_args!(
        "case={case:?}\nhost_dit={host:#x}\nobserved={observed:#x}\nbirth={birth:#x}\nrestored={restored:#x}\nresult={result:?}\nguest_flags={:#x}\n",
        call.state.flags
    ));
    assert_eq!(observed, host, "{} {label} host DIT", case.key());
    assert_eq!(restored, birth, "{} {label} restore birth DIT", case.key());
    result.unwrap()
}
