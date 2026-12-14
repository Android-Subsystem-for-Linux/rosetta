//! 单段汇编包住真实入口，避免将 C ABI caller-saved NZCV 当 Rust 保证。

use super::*;

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".global shim_test_host_nzcv_probe",
    ".hidden shim_test_host_nzcv_probe",
    "shim_test_host_nzcv_probe:",
    "stp x19,x30,[sp,#-16]!",
    "mov x19,x3",
    "adrp x16,shim_enter",
    "add x16,x16,:lo12:shim_enter",
    "msr nzcv,x2",
    "mov x2,xzr",
    "mov x3,#1",
    "blr x16",
    // 返回后的第一条指令立即采样；尚未执行任何 Rust/C wrapper。
    "mrs x1,nzcv",
    "stp x1,x0,[x19]",
    "ldp x19,x30,[sp],#16",
    "ret",
);

unsafe extern "C" {
    fn shim_test_host_nzcv_probe(frame: *mut Frame, code: u64, host_nzcv: u64, output: *mut u64);
}

#[test]
fn raw_normal_entry_restores_host_nzcv_and_returns_guest_nzcv() {
    for case in Case::all().into_iter().take(4) {
        let code = executable(Isa::A64, &case.word.to_le_bytes());
        let entry = code.mapping.execute.as_ptr() as u64 + code.offset as u64;
        for host_nzcv in [0, 0x5000_0000, 0xf000_0000] {
            assert_eq!(host_nzcv & !NZCV, 0); // 绝不将 opaque PSTATE 写入真实 CPU。
            let mut state = input(OPAQUE[0]);
            let mut output = [0; 2];
            let before = state.clone();
            // 这里只走保证成功的 raw normal 路径，未注册异常恢复，
            // 不作为 Fault 链路验收；每次使用全新的 Frame。
            unsafe { shim_test_host_nzcv_probe(&mut state, entry, host_nzcv, output.as_mut_ptr()) };
            state.host_sp = 0;
            state.entry = 0;
            assert_eq!(output[0], host_nzcv, "{case:?}");
            assert_eq!(output[1], if case.adds { ADDED_NZCV } else { INITIAL_NZCV });
            let mut expected = case.after(&before);
            expected.flags = before.flags; // raw entry 尚未经过正常 Registration merge。
            assert_frame(&state, &expected);
            assert_eq!(state.flags & !NZCV, OPAQUE[0]);
            eprintln!(
                "raw entry {} host_nzcv={:#x} restored={:#x} returned_guest_nzcv={:#x}",
                case.name, host_nzcv, output[0], output[1]
            );
        }
    }
}
