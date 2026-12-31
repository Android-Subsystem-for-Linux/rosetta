use super::*;
use crate::{
    abi::{STATUS_FLOAT_DIVIDE_BY_ZERO, STATUS_FLOAT_INVALID_OPERATION, STATUS_FLOAT_STACK_CHECK},
    convert::{LINUX_FPE_FLTDIV, LINUX_FPE_FLTINV, linux_fpe_to_ntstatus},
};

const fn plan(code: i32, eip: u32, ntstatus: i32) -> Wow64ExceptionPlan {
    Wow64ExceptionPlan {
        code,
        eip,
        ntstatus,
    }
}

#[test]
fn linux_fpe_distinguishes_x87_stack_check_from_invalid_op() {
    // 未屏蔽 IE（fcw=0x03fe）且 x87 栈故障（FSW.IE | FSW.SF = 0x0041）-> STATUS_FLOAT_STACK_CHECK。
    let stack_underflow = 0x03fe_u64 | (0x0041_u64 << 16);
    assert_eq!(
        linux_fpe_to_ntstatus(LINUX_FPE_FLTINV, stack_underflow),
        STATUS_FLOAT_STACK_CHECK
    );
    // 未屏蔽 IE 但非栈故障（FSW.SF = 0）-> STATUS_FLOAT_INVALID_OPERATION。
    let plain_invalid = 0x03fe_u64 | (0x0001_u64 << 16);
    assert_eq!(
        linux_fpe_to_ntstatus(LINUX_FPE_FLTINV, plain_invalid),
        STATUS_FLOAT_INVALID_OPERATION
    );
    // x87 IE 已屏蔽（默认 fcw=0x037f）但残留历史 FSW.SF：SIMD FPE_FLTINV 仍报 INVALID_OPERATION。
    let masked_stale_sf = 0x037f_u64 | (0x0041_u64 << 16);
    assert_eq!(
        linux_fpe_to_ntstatus(LINUX_FPE_FLTINV, masked_stale_sf),
        STATUS_FLOAT_INVALID_OPERATION
    );
    // FPE_FLTDIV 即使带有残留 FSW.SF 也保持 STATUS_FLOAT_DIVIDE_BY_ZERO（匹配 exception.c:1772）。
    let div_zero_with_stale_sf = 0x03fb_u64 | (0x0045_u64 << 16);
    assert_eq!(
        linux_fpe_to_ntstatus(LINUX_FPE_FLTDIV, div_zero_with_stale_sf),
        STATUS_FLOAT_DIVIDE_BY_ZERO
    );
}

#[test]
fn wow64_exception_plan_core_faults_and_breakpoints() {
    assert_eq!(
        wow64_exception_plan(ExecutionExit::DivideError, 0, 0x0040_1000, 0),
        plan(0x00, 0x0040_1000, 0)
    );
    // `0xCC` 断点：保持 `pc = int3_pc + 1` 交由 Wine `case 0x03:` + `WOW64_CPUFLAGS_SOFTWARE` 减 1。
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Breakpoint, 0, 0x0038_0001, 0),
        plan(0x03, 0x0038_0001, 0)
    );
    // 2 字节 `CD 03`：`eip` 推进至 `pc + 2`，经 Wine `-1` 对齐到 `pc + 1`。
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Interrupt, 0x03 | (2 << 8), 0x0038_0000, 0),
        plan(0x03, 0x0038_0002, 0)
    );
    assert_eq!(
        wow64_exception_plan(ExecutionExit::GeneralProtection, 0, 0x0038_0060, 0),
        plan(0x0d, 0x0038_0060, 0)
    );
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Unsupported, 0, 0x0038_0070, 0),
        plan(0x06, 0x0038_0070, 0)
    );
}

#[test]
fn wow64_exception_plan_interrupts_and_fpe() {
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Interrupt, 0x2d | (2 << 8), 0x0038_001a, 0),
        plan(0x2d, 0x0038_001a, 0)
    );
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Interrupt, 0x29 | (2 << 8), 0x0038_0020, 0),
        plan(0x29, 0x0038_0020, 0)
    );
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Interrupt, 0xff | (2 << 8), 0x0038_0030, 0),
        plan(0xff, 0x0038_0030, 0)
    );
    assert_eq!(
        wow64_exception_plan(ExecutionExit::Interrupt, 0x2c | (2 << 8), 0x0038_0040, 0),
        plan(
            WOW64_RAISE_USE_RECORD,
            0x0038_0040,
            STATUS_ASSERTION_FAILURE
        )
    );
    assert_eq!(
        wow64_exception_plan(ExecutionExit::FloatingPoint, 3, 0x0038_0050, 0),
        plan(
            WOW64_RAISE_USE_RECORD,
            0x0038_0050,
            STATUS_FLOAT_DIVIDE_BY_ZERO
        )
    );
    // x87 栈下溢（FCW=0x03fe 未屏蔽 IE 且 FSW.IE|SF=0x41）：经 `-1` 投递 STATUS_FLOAT_STACK_CHECK。
    let stack_fault = 0x03fe_u64 | (0x0041_u64 << 16);
    assert_eq!(
        wow64_exception_plan(ExecutionExit::FloatingPoint, 7, 0x0038_0054, stack_fault),
        plan(
            WOW64_RAISE_USE_RECORD,
            0x0038_0054,
            STATUS_FLOAT_STACK_CHECK
        )
    );
}

#[test]
fn arm64ec_cold_exit_splits_debug_and_seh_pc_for_breakpoints_and_int2d() {
    let int2d = 0x2du64 | (2 << 8);
    for service in [1u64, 3, 4, 5] {
        assert_eq!(
            arm64ec_cold_exit_action(
                ExecutionExit::Interrupt as u64,
                int2d,
                0x004c_8b88_002d,
                service,
                0,
                0,
            ),
            Arm64EcColdAction::ResumeAt(0x004c_8b88_0030)
        );
    }
    for service in [0u64, 2, 6, 0xb8b8_b8b8] {
        assert_eq!(
            arm64ec_cold_exit_action(
                ExecutionExit::Interrupt as u64,
                int2d,
                0x004c_8b88_002d,
                service,
                0,
                0,
            ),
            Arm64EcColdAction::Raise {
                debug_pc: 0x004c_8b88_0030,
                seh_pc: 0x004c_8b88_002f,
                rec_pc: 0x004c_8b88_0030,
                desc: Arm64EcExceptionDesc {
                    code: STATUS_BREAKPOINT,
                    flags: 0,
                    num_params: 1,
                    params: [service, 0],
                    first_chance: true,
                },
            }
        );
    }
    let bp_desc = Arm64EcExceptionDesc {
        code: STATUS_BREAKPOINT,
        flags: 0,
        num_params: 1,
        params: [0, 0],
        first_chance: true,
    };
    assert_eq!(
        arm64ec_cold_exit_action(ExecutionExit::Breakpoint as u64, 0, 0x1400_2001, 0, 0, 0),
        Arm64EcColdAction::Raise {
            debug_pc: 0x1400_2001,
            seh_pc: 0x1400_2000,
            rec_pc: 0x1400_2000,
            desc: bp_desc,
        }
    );
    assert_eq!(
        arm64ec_cold_exit_action(
            ExecutionExit::Interrupt as u64,
            0x03 | (2 << 8),
            0x1400_2000,
            0,
            0,
            0,
        ),
        Arm64EcColdAction::Raise {
            debug_pc: 0x1400_2002,
            seh_pc: 0x1400_2001,
            rec_pc: 0x1400_2001,
            desc: bp_desc,
        }
    );
}

#[test]
fn arm64ec_cold_exit_handles_fastfail_invalid_int_and_faults() {
    assert_eq!(
        arm64ec_cold_exit_action(
            ExecutionExit::Interrupt as u64,
            0x29 | (2 << 8),
            0x1400_1000,
            0,
            5,
            0,
        ),
        uniform_raise(
            0x1400_1000,
            Arm64EcExceptionDesc {
                code: STATUS_STACK_BUFFER_OVERRUN,
                flags: EXCEPTION_NONCONTINUABLE,
                num_params: 1,
                params: [5, 0],
                first_chance: false,
            },
        )
    );
    assert_eq!(
        arm64ec_cold_exit_action(
            ExecutionExit::Interrupt as u64,
            0xff | (2 << 8),
            0x1400_3000,
            0,
            0,
            0,
        ),
        uniform_raise(
            0x1400_3000,
            Arm64EcExceptionDesc {
                code: STATUS_ACCESS_VIOLATION,
                flags: 0,
                num_params: 2,
                params: [0, u64::MAX],
                first_chance: true,
            },
        )
    );
    let stack_fault = 0x03fe_u64 | (0x0041_u64 << 16);
    assert_eq!(
        arm64ec_cold_exit_action(
            ExecutionExit::FloatingPoint as u64,
            7,
            0x1400_4000,
            0,
            0,
            stack_fault,
        ),
        uniform_raise(
            0x1400_4000,
            Arm64EcExceptionDesc {
                code: STATUS_FLOAT_STACK_CHECK,
                flags: 0,
                num_params: 0,
                params: [0, 0],
                first_chance: true,
            },
        )
    );
}

#[test]
fn wow64_ss_fault_rollback_distinguishes_pop_ss_and_mov_ss() {
    assert!(is_invalid_wow64_ss_selector(0x00, 0x23));
    assert!(is_invalid_wow64_ss_selector(0x03, 0x23));
    assert!(is_invalid_wow64_ss_selector(0x23, 0x23));
    assert!(is_invalid_wow64_ss_selector(0x20, 0x23));
    assert!(!is_invalid_wow64_ss_selector(0x2b, 0x23));

    // `exceptions[19]`：`push %cs (0x0e); pop %ss (0x17)` -> 回退 1 B EIP 与 4 B ESP。
    assert_eq!(
        wow64_ss_fault_rollback(0x0038_0002, 0x0019_ff00, &[0x0e, 0x17]),
        Wow64SegmentFaultRollback {
            fault_eip: 0x0038_0001,
            rollback_esp: 0x0019_fefc,
        }
    );
    // `data16 pop %ss (66 17)` -> 回退 2 B EIP 与 2 B ESP。
    assert_eq!(
        wow64_ss_fault_rollback(0x0038_0004, 0x0019_ff00, &[0x90, 0x66, 0x17]),
        Wow64SegmentFaultRollback {
            fault_eip: 0x0038_0002,
            rollback_esp: 0x0019_fefe,
        }
    );
    // `mov ss, [edi] (8e 17)` 与 `mov ss, [eax + 0x17] (8e 50 17)`：绝不误回退 ESP。
    assert_eq!(
        wow64_ss_fault_rollback(0x0038_0012, 0x0019_ff00, &[0x90, 0x8e, 0x17]),
        Wow64SegmentFaultRollback {
            fault_eip: 0x0038_0010,
            rollback_esp: 0x0019_ff00,
        }
    );
    assert_eq!(
        wow64_ss_fault_rollback(0x0038_0013, 0x0019_ff00, &[0x8e, 0x50, 0x17]),
        Wow64SegmentFaultRollback {
            fault_eip: 0x0038_0010,
            rollback_esp: 0x0019_ff00,
        }
    );
    assert_eq!(
        wow64_ss_fault_rollback(0x0038_0012, 0x0019_ff00, &[0x8e, 0xd0]),
        Wow64SegmentFaultRollback {
            fault_eip: 0x0038_0010,
            rollback_esp: 0x0019_ff00,
        }
    );
}
