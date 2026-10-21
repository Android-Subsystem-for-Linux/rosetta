//! 汇编直接观察宿主状态；C ABI 返回前采样，随后恢复测试线程原 DIT。

use super::*;

mod entry;

// 数字系统寄存器是 DIT 的真实编码；不对整个测试二进制启用 +dit。
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".global shim_test_dit_raw_host",
    ".hidden shim_test_dit_raw_host",
    "shim_test_dit_raw_host:",
    "hint #34",
    "stp x19,x20,[sp,#-32]!",
    "stp x21,x30,[sp,#16]",
    "mov x19,x4",
    "mrs x20,S3_3_C4_C2_5",
    "mrs x21,nzcv",
    "adrp x16,shim_enter_dit",
    "add x16,x16,:lo12:shim_enter_dit",
    "msr S3_3_C4_C2_5,x2",
    "msr nzcv,x3",
    "mov x2,xzr",
    "blr x16",
    "mrs x1,nzcv", // 返回第一条指令，不能经过普通 Rust/C 采样 NZCV。
    "mrs x2,S3_3_C4_C2_5",
    "stp x1,x2,[x19]",
    "str x0,[x19,#16]",
    "msr S3_3_C4_C2_5,x20", // 在回 Rust 前恢复外层测试线程原值。
    "msr nzcv,x21",
    "ldp x21,x30,[sp,#16]",
    "ldp x19,x20,[sp],#32",
    "ret",
    ".p2align 4",
    ".global shim_test_dit_callback_host",
    ".hidden shim_test_dit_callback_host",
    "shim_test_dit_callback_host:",
    "hint #34",
    "stp x19,x20,[sp,#-32]!",
    "stp x21,x30,[sp,#16]",
    "mov x19,x3",
    "mov x21,x0",
    "mrs x20,S3_3_C4_C2_5",
    "msr S3_3_C4_C2_5,x2",
    "mov x0,x1",
    "blr x21",
    "mrs x0,S3_3_C4_C2_5", // callback 返回第一条指令；不声称 NZCV C ABI 保证。
    "str x0,[x19]",
    "msr S3_3_C4_C2_5,x20",
    "ldp x21,x30,[sp,#16]",
    "ldp x19,x20,[sp],#32",
    "ret",
);

unsafe extern "C" {
    fn shim_test_dit_raw_host(
        frame: *mut Frame,
        code: u64,
        host_dit: u64,
        host_nzcv: u64,
        output: *mut u64,
    );
    fn shim_test_dit_callback_host(
        callback: unsafe extern "C" fn(*mut libc::c_void),
        argument: *mut libc::c_void,
        host_dit: u64,
        output: *mut u64,
    );
}

/// 即使外层断言 panic，也不将错误的被测 DIT 留给复用该线程的后续测试。
pub(super) struct RestoreDit(u64);

impl RestoreDit {
    pub(super) fn capture() -> Self {
        let value;
        unsafe {
            core::arch::asm!("mrs {},S3_3_C4_C2_5", out(reg) value, options(nomem, nostack, preserves_flags))
        };
        Self(value)
    }
}

impl Drop for RestoreDit {
    fn drop(&mut self) {
        unsafe {
            core::arch::asm!("msr S3_3_C4_C2_5,{}", in(reg) self.0, options(nomem, nostack, preserves_flags))
        };
    }
}

struct Call<'a> {
    thread: &'a mut ExecutionThread,
    code: &'a Executable,
    state: &'a mut Frame,
    window: u64,
    result: Option<io::Result<Stop>>,
}

unsafe extern "C" fn invoke(argument: *mut libc::c_void) {
    // 指针指向外层同步持有且尚未借出的 Call；不在 C 回调内断言、格式化或 panic。
    let call = unsafe { &mut *argument.cast::<Call<'_>>() };
    call.result = Some(unsafe { call.thread.run(call.code, call.state, call.window) });
}

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn raw_normal_thunk_restores_host_dit_nzcv_and_returns_guest_pstate() {
    require_dit();
    let original = RestoreDit::capture();
    let mut arena = Arena::new(1 << 20).unwrap();
    for initial in [false, true] {
        for case in Case::all().into_iter().take(5) {
            let before = input(initial, OPAQUE[0]);
            let after = case.after(&before);
            let name = format!("host-raw-{}-{initial}", case.name);
            let code = publish(&mut arena, &name, &case.words(&before));
            for host_dit in [0, DIT] {
                for host_nzcv in [0, 0x5000_0000, NZCV] {
                    let mut state = before.clone();
                    let mut output = [u64::MAX; 3];
                    // 仅无故障 raw 路径；每次新 Frame，不复用私有入场字段。
                    unsafe {
                        shim_test_dit_raw_host(
                            &mut state,
                            native_address(&code, 0),
                            host_dit,
                            host_nzcv,
                            output.as_mut_ptr(),
                        )
                    };
                    let restored = RestoreDit::capture();
                    state.host_sp = 0;
                    state.entry = 0;
                    record(
                        &format!("{name}-{host_dit:x}-{host_nzcv:x}"),
                        code.artifact(),
                        &format!(
                            "host_dit={host_dit:#x} host_nzcv={host_nzcv:#x} output={output:x?}\nframe={state:#?}"
                        ),
                    );
                    assert_eq!(restored.0, original.0);
                    assert_eq!(
                        output,
                        [host_nzcv, host_dit, after.flags & (NZCV | DIT)],
                        "{name}"
                    );
                    let mut expected = after.clone();
                    expected.flags = before.flags; // raw 返回尚未经 Registration 的合并。
                    assert_frame(&state, &expected);
                }
            }
        }
    }
}

#[test]
#[ignore = "requires FEAT_DIT execution environment"]
fn real_fault_callback_restores_both_host_dit_values_before_rust_returns() {
    require_dit();
    let original = RestoreDit::capture();
    let mut arena = Arena::new(1 << 20).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let page = faults::Page::new();
    for initial in [false, true] {
        for source in [0xf940_0021, 0xf900_0020] {
            let name = format!("host-fault-{initial}-{source:08x}");
            let code = publish(
                &mut arena,
                &name,
                &[msr_immediate(u32::from(!initial)), source],
            );
            let memory_pc = faults::memory_pc(&code, source);
            for host_dit in [0, DIT] {
                let mut state = input(initial, OPAQUE[1]);
                state.gpr[1] = 32;
                let mut expected = state.clone();
                expected.flags ^= DIT;
                expected.pc = PC + 4;
                let mut call = Call {
                    thread: &mut thread,
                    code: &code,
                    state: &mut state,
                    window: page.base(),
                    result: None,
                };
                let mut observed = u64::MAX;
                unsafe {
                    shim_test_dit_callback_host(
                        invoke,
                        std::ptr::from_mut(&mut call).cast(),
                        host_dit,
                        &mut observed,
                    )
                };
                let result = call.result.take().expect("callback must store its Result");
                let restored = RestoreDit::capture();
                record(
                    &format!("{name}-{host_dit:x}"),
                    code.artifact(),
                    &format!(
                        "host_dit={host_dit:#x} observed={observed:#x} result={result:?}\nframe={state:#?}"
                    ),
                );
                assert_eq!(restored.0, original.0);
                assert_eq!(observed, host_dit);
                let Stop::Fault(fault) = result.unwrap() else {
                    panic!("expected real PROT_NONE fault")
                };
                assert_eq!((fault.signal(), fault.address()), (libc::SIGSEGV, 32));
                assert_eq!(fault.native_pc, Some(memory_pc));
                assert_frame(&state, &expected);
                assert_eq!(state.window_base, page.base());
            }
        }
    }
}
