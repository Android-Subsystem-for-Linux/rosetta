//! ARM64EC 与 WoW64 的 `/dev/xta64` 异常与软件中断协议分发（纯 `no_std` 逻辑）。
//!
//! 严格对齐 Wine 11.16：
//! - WoW64：`dlls/wow64/syscall.c:1626-1715` `Wow64RaiseException(int code, EXCEPTION_RECORD *rec)`
//!   与 `:252` `WOW64_CPUFLAGS_SOFTWARE` 断点 `Eip--` 规则；
//! - ARM64EC：`dlls/ntdll/unix/signal_x86_64.c:1906-1936` `INT 0x29`/`0x2c`/`0x2d` 及
//!   `dlls/ntdll/tests/exception.c` 断点与调试服务约定。
#![forbid(unsafe_code)]

use crate::{
    abi::{
        EXCEPTION_NONCONTINUABLE, STATUS_ACCESS_VIOLATION, STATUS_ASSERTION_FAILURE,
        STATUS_BREAKPOINT, STATUS_ILLEGAL_INSTRUCTION, STATUS_INTEGER_DIVIDE_BY_ZERO,
        STATUS_STACK_BUFFER_OVERRUN,
    },
    convert::linux_fpe_to_ntstatus,
};
use asl_abi_shim::ExecutionExit;

/// 传给 `Wow64RaiseException(code, rec)` 的哨兵值：告知 Wine 直接使用调用方填写的 `*rec`。
pub const WOW64_RAISE_USE_RECORD: i32 = -1;

/// `asl.xtajit.dll` 向 `wow64!Wow64RaiseException` 发起异常投递的精确参数计划。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wow64ExceptionPlan {
    /// 第 1 参数：x86 中断向量号（`0x00`/`0x03`/`0x06`/`0x0d`/`0x29`/`0x2d` 等）或 `-1`（使用 `*rec`）。
    pub code: i32,
    /// 调用前写入 `WOW64_CONTEXT.Eip` 的 32 位 PC（由 Wine `Wow64RaiseException` 与
    /// `call_user_exception_dispatcher` 按向量号进一步修正）。
    pub eip: u32,
    /// 当 `code == WOW64_RAISE_USE_RECORD` 时写入 `EXCEPTION_RECORD.ExceptionCode` 的 NTSTATUS。
    pub ntstatus: i32,
}

/// 按 Wine 11.16 `Wow64RaiseException(int code, EXCEPTION_RECORD *rec)` 协议构造 32 位异常投递计划。
#[inline]
pub const fn wow64_exception_plan(exit: ExecutionExit, detail: u64, pc: u32) -> Wow64ExceptionPlan {
    match exit {
        ExecutionExit::DivideError => Wow64ExceptionPlan {
            code: 0x00,
            eip: pc,
            ntstatus: 0,
        },
        ExecutionExit::Breakpoint => {
            // `shim` 已将 `pc` 推进至 `0xCC` 之后（`int3_pc + 1`）。
            // Wine `case 0x03:` 设 `ExceptionAddress = Eip - 1`，且在 `WOW64_CPUFLAGS_SOFTWARE`
            // 置位时于 `call_user_exception_dispatcher` 执行 `stack->context.Eip--`，两者均精确落回 `int3_pc`。
            Wow64ExceptionPlan {
                code: 0x03,
                eip: pc,
                ntstatus: 0,
            }
        }
        ExecutionExit::Interrupt => {
            let vector = (detail & 0xff) as u8;
            let len = ((detail >> 8) & 0xff) as u32;
            let inst_len = if len != 0 { len } else { 2 };
            match vector {
                // 2 字节 `CD 03`（`int $0x3`）：推进至指令末尾后再由 Wine `-1` 对齐到 `pc + 1`。
                0x03 => Wow64ExceptionPlan {
                    code: 0x03,
                    eip: pc.wrapping_add(inst_len),
                    ntstatus: 0,
                },
                // Wine `Wow64RaiseException` switch 未列出 `0x2c`，传 `-1` 保留 `STATUS_ASSERTION_FAILURE`。
                0x2c => Wow64ExceptionPlan {
                    code: WOW64_RAISE_USE_RECORD,
                    eip: pc,
                    ntstatus: STATUS_ASSERTION_FAILURE,
                },
                // 其余向量（含 `0x29` `__fastfail`、`0x2d` 调试服务及非法用户态 `INT n`）直接传向量号。
                _ => Wow64ExceptionPlan {
                    code: vector as i32,
                    eip: pc,
                    ntstatus: 0,
                },
            }
        }
        ExecutionExit::FloatingPoint => Wow64ExceptionPlan {
            code: WOW64_RAISE_USE_RECORD,
            eip: pc,
            ntstatus: linux_fpe_to_ntstatus(detail),
        },
        ExecutionExit::GeneralProtection => Wow64ExceptionPlan {
            code: 0x0d,
            eip: pc,
            ntstatus: 0,
        },
        ExecutionExit::Unsupported
        | ExecutionExit::Syscall
        | ExecutionExit::Retry
        | ExecutionExit::Returned
        | ExecutionExit::NativeTarget
        | ExecutionExit::SegmentLoad => Wow64ExceptionPlan {
            code: 0x06,
            eip: pc,
            ntstatus: 0,
        },
    }
}

/// 判定 32 位 WoW64 下向 `SS` 加载的选择子是否非法（空选择子 `0..=3` 或与当前 `CS` 相同）。
#[inline]
pub const fn is_invalid_wow64_ss_selector(selector: u16, current_cs: u16) -> bool {
    (selector & !3) == 0 || (selector | 3) == (current_cs | 3)
}

/// 拒绝非法 `SS` 加载后的寄存器回退结果（供 `Wow64RaiseException(-1, rec)` 抛 `STATUS_ACCESS_VIOLATION`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wow64SegmentFaultRollback {
    pub fault_eip: u32,
    pub rollback_esp: u32,
}

/// 根据 `X86SegmentLoad` 退出时 `next_pc` 紧前字节（最多 3 字节）区分 `POP SS` 与 `MOV SS`，
/// 精确回退故障指令起始 `EIP` 与栈指针 `ESP`（对齐 `backend/control/x64/x86.rs:455-486`）。
#[inline]
pub const fn wow64_ss_fault_rollback(
    next_pc: u32,
    esp: u32,
    prev_bytes: &[u8],
) -> Wow64SegmentFaultRollback {
    let n = prev_bytes.len();
    // 2 字节 `MOV SS, r/m16`（`8e /2` 且 mod=00 无 SIB/disp32 或 mod=11），避免将 `8e 17`（`mov ss, [edi]`）误判为 `POP SS`。
    if n >= 2 && prev_bytes[n - 2] == 0x8e {
        let m = prev_bytes[n - 1];
        let is_ss = ((m >> 3) & 7) == 2;
        let mod_bits = m & 0xc0;
        let rm = m & 7;
        if is_ss && (mod_bits == 0xc0 || (mod_bits == 0x00 && rm != 4 && rm != 5)) {
            return Wow64SegmentFaultRollback {
                fault_eip: next_pc.wrapping_sub(2),
                rollback_esp: esp,
            };
        }
    }
    // 3 字节 `MOV SS, [reg + disp8]`（`8e /2 disp8`，mod=01 且无 SIB），避免将 `disp8 == 0x17` 误判为 `POP SS`。
    if n >= 3 && prev_bytes[n - 3] == 0x8e {
        let m = prev_bytes[n - 2];
        if ((m >> 3) & 7) == 2 && (m & 0xc0) == 0x40 && (m & 7) != 4 {
            return Wow64SegmentFaultRollback {
                fault_eip: next_pc.wrapping_sub(3),
                rollback_esp: esp,
            };
        }
    }
    // 16 位前缀 `66 17`（`data16 pop ss`）：指令长 2 字节、弹栈 2 字节。
    if n >= 2 && prev_bytes[n - 2] == 0x66 && prev_bytes[n - 1] == 0x17 {
        return Wow64SegmentFaultRollback {
            fault_eip: next_pc.wrapping_sub(2),
            rollback_esp: esp.wrapping_sub(2),
        };
    }
    // 32 位默认 `17`（`pop ss`）：指令长 1 字节、弹栈 4 字节。
    if n >= 1 && prev_bytes[n - 1] == 0x17 {
        return Wow64SegmentFaultRollback {
            fault_eip: next_pc.wrapping_sub(1),
            rollback_esp: esp.wrapping_sub(4),
        };
    }
    // 其余多字节 `MOV SS`（SIB/disp32）：绝不误回退 `ESP`。
    Wow64SegmentFaultRollback {
        fault_eip: next_pc,
        rollback_esp: esp,
    }
}

/// `asl.xtajit64.dll` 投递给 `NtRaiseException` 的异常记录描述。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm64EcExceptionDesc {
    pub code: i32,
    pub flags: u32,
    pub num_params: u32,
    pub params: [u64; 2],
    pub first_chance: bool,
}

/// `asl.xtajit64.dll` 非 `Retry`/非 `SYSCALL` 冷退后的分发动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm64EcColdAction {
    /// `INT 0x2d` 在 `RAX ∈ {1, 3, 4, 5}` 时静默跳过 3 字节（`cd 2d` + 1 字节）继续执行。
    ResumeAt(u64),
    /// 按 Wine 11.16 `signal_x86_64.c:1493,1931` 拆分调试器与 VEH/SEH 看到的 PC：
    /// - `debug_pc`：写入传给 `NtRaiseException`（`send_debug_event`/`DBG_CONTINUE`）的 `ctx.rip`；
    /// - `seh_pc`：写入 `Arm64EcThreadState.registers.pc`，供 `DBG_EXCEPTION_NOT_HANDLED` 或无调试器时
    ///   经 `ResetToConsistentState` 导出给 VEH/SEH；
    /// - `rec_pc`：写入初始 `EXCEPTION_RECORD.ExceptionAddress`。
    Raise {
        debug_pc: u64,
        seh_pc: u64,
        rec_pc: u64,
        desc: Arm64EcExceptionDesc,
    },
}

#[inline]
const fn uniform_raise(pc: u64, desc: Arm64EcExceptionDesc) -> Arm64EcColdAction {
    Arm64EcColdAction::Raise {
        debug_pc: pc,
        seh_pc: pc,
        rec_pc: pc,
        desc,
    }
}

#[inline]
const fn arm64ec_interrupt_action(detail: u64, pc: u64, rax: u64, rcx: u64) -> Arm64EcColdAction {
    let vector = (detail & 0xff) as u8;
    let len = (detail >> 8) & 0xff;
    let inst_len = if len != 0 { len } else { 2 };
    match vector {
        0x2d => {
            let after = pc.wrapping_add(inst_len);
            let skipped = after.wrapping_add(1);
            match rax {
                // BREAKPOINT_PRINT(1), LOAD_SYMBOLS(3), UNLOAD_SYMBOLS(4), COMMAND_STRING(5)
                1 | 3 | 4 | 5 => Arm64EcColdAction::ResumeAt(skipped),
                // Wine `signal_x86_64.c:1931`：调试器见 `pc + 3`（`DBG_CONTINUE` 跳过 1 B）；
                // VEH/SEH 经 `ResetToConsistentState` 见 `pc + 2`（`exception.c:4084,9591,9677`）。
                _ => Arm64EcColdAction::Raise {
                    debug_pc: skipped,
                    seh_pc: after,
                    rec_pc: skipped,
                    desc: Arm64EcExceptionDesc {
                        code: STATUS_BREAKPOINT,
                        flags: 0,
                        num_params: 1,
                        params: [rax, 0],
                        first_chance: true,
                    },
                },
            }
        }
        0x29 => uniform_raise(
            pc,
            Arm64EcExceptionDesc {
                code: STATUS_STACK_BUFFER_OVERRUN,
                flags: EXCEPTION_NONCONTINUABLE,
                num_params: 1,
                params: [rcx, 0],
                first_chance: false,
            },
        ),
        0x2c => uniform_raise(
            pc,
            Arm64EcExceptionDesc {
                code: STATUS_ASSERTION_FAILURE,
                flags: 0,
                num_params: 0,
                params: [0, 0],
                first_chance: true,
            },
        ),
        0x03 => {
            // 2 字节 `CD 03`：调试器见指令末尾 `pc + 2`（`exception.c:4093`），
            // VEH/SEH 见 `pc + 1`（`exception.c:10049-10051`）。
            let end = pc.wrapping_add(inst_len);
            let fault = end.wrapping_sub(1);
            Arm64EcColdAction::Raise {
                debug_pc: end,
                seh_pc: fault,
                rec_pc: fault,
                desc: Arm64EcExceptionDesc {
                    code: STATUS_BREAKPOINT,
                    flags: 0,
                    num_params: 1,
                    params: [0, 0],
                    first_chance: true,
                },
            }
        }
        _ => uniform_raise(
            pc,
            Arm64EcExceptionDesc {
                code: STATUS_ACCESS_VIOLATION,
                flags: 0,
                num_params: 2,
                params: [0, u64::MAX],
                first_chance: true,
            },
        ),
    }
}

/// 按 Wine 11.16 `signal_x86_64.c:1493,1906-1936` 与 `exception.c` 约定解析 64 位 ARM64EC 异常分发动作。
#[inline]
pub const fn arm64ec_cold_exit_action(
    exit_raw: u64,
    detail: u64,
    pc: u64,
    rax: u64,
    rcx: u64,
) -> Arm64EcColdAction {
    if exit_raw == ExecutionExit::Breakpoint as u64 {
        // 1 字节 `0xCC`（`shim` 已推进至 `orig + 1`）：调试器见 `orig + 1`（直接 `DBG_CONTINUE` 续行），
        // VEH/SEH 经 `ResetToConsistentState` 见 `orig`。
        let fault = pc.wrapping_sub(1);
        return Arm64EcColdAction::Raise {
            debug_pc: pc,
            seh_pc: fault,
            rec_pc: fault,
            desc: Arm64EcExceptionDesc {
                code: STATUS_BREAKPOINT,
                flags: 0,
                num_params: 1,
                params: [0, 0],
                first_chance: true,
            },
        };
    }
    if exit_raw == ExecutionExit::DivideError as u64 {
        return uniform_raise(
            pc,
            Arm64EcExceptionDesc {
                code: STATUS_INTEGER_DIVIDE_BY_ZERO,
                flags: 0,
                num_params: 0,
                params: [0, 0],
                first_chance: true,
            },
        );
    }
    if exit_raw == ExecutionExit::FloatingPoint as u64 {
        return uniform_raise(
            pc,
            Arm64EcExceptionDesc {
                code: linux_fpe_to_ntstatus(detail),
                flags: 0,
                num_params: 0,
                params: [0, 0],
                first_chance: true,
            },
        );
    }
    if exit_raw == ExecutionExit::GeneralProtection as u64 {
        return uniform_raise(
            pc,
            Arm64EcExceptionDesc {
                code: STATUS_ACCESS_VIOLATION,
                flags: 0,
                num_params: 2,
                params: [0, u64::MAX],
                first_chance: true,
            },
        );
    }
    if exit_raw == ExecutionExit::Interrupt as u64 {
        return arm64ec_interrupt_action(detail, pc, rax, rcx);
    }
    uniform_raise(
        pc,
        Arm64EcExceptionDesc {
            code: STATUS_ILLEGAL_INSTRUCTION,
            flags: 0,
            num_params: 0,
            params: [0, 0],
            first_chance: true,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::STATUS_FLOAT_DIVIDE_BY_ZERO;

    const fn plan(code: i32, eip: u32, ntstatus: i32) -> Wow64ExceptionPlan {
        Wow64ExceptionPlan {
            code,
            eip,
            ntstatus,
        }
    }

    #[test]
    fn wow64_exception_plan_core_faults_and_breakpoints() {
        assert_eq!(
            wow64_exception_plan(ExecutionExit::DivideError, 0, 0x0040_1000),
            plan(0x00, 0x0040_1000, 0)
        );
        // `0xCC` 断点：保持 `pc = int3_pc + 1` 交由 Wine `case 0x03:` + `WOW64_CPUFLAGS_SOFTWARE` 减 1。
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Breakpoint, 0, 0x0038_0001),
            plan(0x03, 0x0038_0001, 0)
        );
        // 2 字节 `CD 03`：`eip` 推进至 `pc + 2`，经 Wine `-1` 对齐到 `pc + 1`。
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Interrupt, 0x03 | (2 << 8), 0x0038_0000),
            plan(0x03, 0x0038_0002, 0)
        );
        assert_eq!(
            wow64_exception_plan(ExecutionExit::GeneralProtection, 0, 0x0038_0060),
            plan(0x0d, 0x0038_0060, 0)
        );
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Unsupported, 0, 0x0038_0070),
            plan(0x06, 0x0038_0070, 0)
        );
    }

    #[test]
    fn wow64_exception_plan_interrupts_and_fpe() {
        // `INT 0x2d` / `INT 0x29` / 非法 `INT 0xff` 直接传向量号。
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Interrupt, 0x2d | (2 << 8), 0x0038_001a),
            plan(0x2d, 0x0038_001a, 0)
        );
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Interrupt, 0x29 | (2 << 8), 0x0038_0020),
            plan(0x29, 0x0038_0020, 0)
        );
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Interrupt, 0xff | (2 << 8), 0x0038_0030),
            plan(0xff, 0x0038_0030, 0)
        );
        // `INT 0x2c` 与浮点异常传 `-1` 走自定义 `EXCEPTION_RECORD`。
        assert_eq!(
            wow64_exception_plan(ExecutionExit::Interrupt, 0x2c | (2 << 8), 0x0038_0040),
            plan(
                WOW64_RAISE_USE_RECORD,
                0x0038_0040,
                STATUS_ASSERTION_FAILURE
            )
        );
        assert_eq!(
            wow64_exception_plan(ExecutionExit::FloatingPoint, 3, 0x0038_0050),
            plan(
                WOW64_RAISE_USE_RECORD,
                0x0038_0050,
                STATUS_FLOAT_DIVIDE_BY_ZERO
            )
        );
    }

    #[test]
    fn arm64ec_cold_exit_splits_debug_and_seh_pc_for_breakpoints_and_int2d() {
        let int2d = 0x2du64 | (2 << 8);
        // RAX ∈ {1, 3, 4, 5} 静默跳过 3 字节。
        for service in [1u64, 3, 4, 5] {
            assert_eq!(
                arm64ec_cold_exit_action(
                    ExecutionExit::Interrupt as u64,
                    int2d,
                    0x004c_8b88_002d,
                    service,
                    0,
                ),
                Arm64EcColdAction::ResumeAt(0x004c_8b88_0030)
            );
        }
        // RAX ∉ {1, 3, 4, 5}：调试器见 `0x30`，VEH/SEH 见 `0x2f`。
        for service in [0u64, 2, 6, 0xb8b8_b8b8] {
            assert_eq!(
                arm64ec_cold_exit_action(
                    ExecutionExit::Interrupt as u64,
                    int2d,
                    0x004c_8b88_002d,
                    service,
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
        // 1 字节 `0xCC` 与 2 字节 `CD 03` 断点：调试器见指令末尾，VEH/SEH 见末尾 - 1。
        let bp_desc = Arm64EcExceptionDesc {
            code: STATUS_BREAKPOINT,
            flags: 0,
            num_params: 1,
            params: [0, 0],
            first_chance: true,
        };
        assert_eq!(
            arm64ec_cold_exit_action(ExecutionExit::Breakpoint as u64, 0, 0x1400_2001, 0, 0),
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
        // INT 0x29 (__fastfail)：不可继续、second-chance、参数为 RCX。
        assert_eq!(
            arm64ec_cold_exit_action(
                ExecutionExit::Interrupt as u64,
                0x29 | (2 << 8),
                0x1400_1000,
                0,
                5,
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
        // 非法用户态 `INT 0xff`：`STATUS_ACCESS_VIOLATION` + `[0, u64::MAX]`。
        assert_eq!(
            arm64ec_cold_exit_action(
                ExecutionExit::Interrupt as u64,
                0xff | (2 << 8),
                0x1400_3000,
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
}
