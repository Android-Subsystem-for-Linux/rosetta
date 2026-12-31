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
        CONTEXT_I386_EXTENDED_REGISTERS, CONTEXT_I386_FLOATING_POINT, EXCEPTION_NONCONTINUABLE,
        STATUS_ACCESS_VIOLATION, STATUS_ASSERTION_FAILURE, STATUS_BREAKPOINT,
        STATUS_ILLEGAL_INSTRUCTION, STATUS_INTEGER_DIVIDE_BY_ZERO, STATUS_STACK_BUFFER_OVERRUN,
        WOW64_CPURESERVED_FLAG_RESET_STATE, Wow64Context, Wow64CpuReserved, Wow64ThreadState,
    },
    convert::{
        linux_fpe_to_ntstatus, state_to_wow64_context, wow64_context_to_state, wow64_fpu_to_state,
    },
};
use asl_abi_shim::{
    EXECUTION_SEG_CS, EXECUTION_SEG_DS, EXECUTION_SEG_ES, EXECUTION_SEG_FS, EXECUTION_SEG_GS,
    EXECUTION_SEG_SS, ExecutionExit,
};
use core::sync::atomic::{Ordering, compiler_fence};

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
pub const fn wow64_exception_plan(
    exit: ExecutionExit,
    detail: u64,
    pc: u32,
    fp_status: u64,
) -> Wow64ExceptionPlan {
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
            ntstatus: linux_fpe_to_ntstatus(detail, fp_status),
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
    fp_status: u64,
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
                code: linux_fpe_to_ntstatus(detail, fp_status),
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

/// 按 Wine 11.16 `context_from_server` 寄存器分组比对 `*live` 与 `*expected`，
/// 仅将远端信号（`usr1_handler -> wait_suspend`）改写过的分组合入 `state`，避免未改组的旧值覆写实时状态。
fn merge_external_wow64_changes(
    live: &Wow64Context,
    expected: &Wow64Context,
    state: &mut Wow64ThreadState,
) -> (bool, bool) {
    let mut changed = false;
    if live.ebp != expected.ebp
        || live.esp != expected.esp
        || live.eip != expected.eip
        || live.seg_cs != expected.seg_cs
        || live.seg_ss != expected.seg_ss
        || live.eflags != expected.eflags
    {
        state.registers.gpr[4] = u64::from(live.esp);
        state.registers.gpr[5] = u64::from(live.ebp);
        state.registers.pc = u64::from(live.eip);
        state.registers.flags = u64::from(live.eflags | 2);
        state.segments.selectors[EXECUTION_SEG_CS as usize] = live.seg_cs as u16;
        state.segments.selectors[EXECUTION_SEG_SS as usize] = live.seg_ss as u16;
        changed = true;
    }
    if live.eax != expected.eax
        || live.ebx != expected.ebx
        || live.ecx != expected.ecx
        || live.edx != expected.edx
        || live.esi != expected.esi
        || live.edi != expected.edi
    {
        state.registers.gpr[0] = u64::from(live.eax);
        state.registers.gpr[1] = u64::from(live.ecx);
        state.registers.gpr[2] = u64::from(live.edx);
        state.registers.gpr[3] = u64::from(live.ebx);
        state.registers.gpr[6] = u64::from(live.esi);
        state.registers.gpr[7] = u64::from(live.edi);
        changed = true;
    }
    let segments_changed = live.seg_ds != expected.seg_ds
        || live.seg_es != expected.seg_es
        || live.seg_fs != expected.seg_fs
        || live.seg_gs != expected.seg_gs;
    if segments_changed {
        state.segments.selectors[EXECUTION_SEG_ES as usize] = live.seg_es as u16;
        state.segments.selectors[EXECUTION_SEG_DS as usize] = live.seg_ds as u16;
        state.segments.selectors[EXECUTION_SEG_FS as usize] = live.seg_fs as u16;
        state.segments.selectors[EXECUTION_SEG_GS as usize] = live.seg_gs as u16;
        changed = true;
    }
    let fp_changed = live.float_save != expected.float_save;
    let ext_changed = live.extended_registers != expected.extended_registers;
    if fp_changed || ext_changed {
        let mut fpu_ctx = *live;
        fpu_ctx.context_flags = (if fp_changed {
            CONTEXT_I386_FLOATING_POINT
        } else {
            0
        }) | (if ext_changed {
            CONTEXT_I386_EXTENDED_REGISTERS
        } else {
            0
        });
        wow64_fpu_to_state(&fpu_ctx, state);
        changed = true;
    }
    (changed, segments_changed)
}

/// 协调 `BTCpuSimulate` 入场前及 `ExecutionExit::Retry` 退场后的 `WOW64_CONTEXT` 与 `state` 同步。
///
/// Wine 11.16 ARM64 `usr1_handler -> wait_suspend -> contexts_from_server` 收到远端 `SetThreadContext`
/// 后直接改写 `*ctx` 但不置位 `WOW64_CPURESERVED_FLAG_RESET_STATE`（`signal_arm64.c:553,1405`）。
/// 本函数同时响应显式 `RESET_STATE` 与 `*ctx` 相对本线程上次提交快照 `*expected` 的分组差异，
/// 既防止 `Retry` 路径把远端新 `Eip` 覆写回旧循环，又保证未改 `SetThreadContext` 时实时状态无损。
/// 返回 `true` 时调用方须按 `(*ctx).seg_fs` 刷新 `state.segments.fs` 基址。
pub fn reconcile_wow64_retry_context(
    cpu: &mut Wow64CpuReserved,
    ctx: &mut Wow64Context,
    expected: &mut Wow64Context,
    state: &mut Wow64ThreadState,
    flush_if_unchanged: bool,
) -> bool {
    compiler_fence(Ordering::SeqCst);
    if (cpu.flags & WOW64_CPURESERVED_FLAG_RESET_STATE) != 0 {
        cpu.flags &= !WOW64_CPURESERVED_FLAG_RESET_STATE;
        compiler_fence(Ordering::SeqCst);
        let live = *ctx;
        wow64_context_to_state(&live, state);
        *expected = live;
        return true;
    }
    let live = *ctx;
    let (changed, segments_changed) = merge_external_wow64_changes(&live, expected, state);
    if changed || flush_if_unchanged {
        let mut next = live;
        state_to_wow64_context(state, &mut next);
        *ctx = next;
        compiler_fence(Ordering::SeqCst);
        *expected = next;
    }
    segments_changed
}

#[cfg(test)]
#[path = "exception_tests.rs"]
mod tests;
