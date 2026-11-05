//! 显式实现的 EL0 系统操作；不放行任意 SYS/MRS/MSR。

mod barrier;
mod cache;

use super::register;
use crate::{
    ir::*,
    target::A64Features,
    x64rt::{X64RT_ENTER_HLT, X64RT_RETURN_HLT},
};

pub(super) fn decode(word: u32, pc: u64, features: A64Features) -> Option<Operation> {
    if word & 0xffff_f01f == 0xd503_201f {
        // HINT 空间：NOP、YIELD、WFE/WFI、SEV、PAuth 的 SP/1716 形式、BTI、CSDB 等。
        // Sentry 不向 guest 提供 PAuth、BTI 与 GCS（cpuid.AllowedHWCap1/2），按架构
        // 这些编码都是 NOP。不能原样执行：宿主启用 PAuth 时 PACIASP 会用 Android
        // 的密钥改写 LR。等待类提示按 NOP 执行也合法，guest 的等待循环照常轮询。
        return Some(Operation::Nop);
    }
    if word & 0xffe0_001f == 0xd440_0000 {
        let (kind, target) = match (word >> 5) as u16 {
            X64RT_ENTER_HLT => (ExitKind::X64rtEnter, pc + 4),
            X64RT_RETURN_HLT => (ExitKind::X64rtReturn, pc + 4),
            _ => (ExitKind::UndefinedInstruction, pc),
        };
        return Some(Operation::Exit {
            kind,
            target: Value::Immediate(target),
            condition: None,
        });
    }
    if word & 0xffe0_001f == 0xd420_0000 {
        // BRK 的真实 EL0 陷阱交给现有精确恢复，不能当作未实现系统操作。
        return Some(Operation::A64 {
            word,
            registers: [None; 4],
            reads: 0,
            writes: 0,
        });
    }
    if matches!(word & !31, 0xd53b_e000 | 0xd53b_e040) {
        // CNTFRQ/CNTVCT 与 Sentry 的采样和 vDSO 使用同一宿主计数域。
        // 只允许这两个只读寄存器，不能借用宿主 timer 控制或 PMU 状态。
        return Some(Operation::A64 {
            word,
            registers: [Some(register(word)), None, None, None],
            reads: 0,
            writes: 1,
        });
    }
    // NZCV、FPCR、FPSR 在整个原生调用期间就是 guest 值（入场装入、离场保存），
    // 原样执行，只重命名 Rt。
    let transfer = match word & !31 {
        0xd53b_4200 | 0xd53b_4400 | 0xd53b_4420 => Some((0, 1)),
        0xd51b_4200 | 0xd51b_4400 | 0xd51b_4420 => Some((1, 0)),
        _ => None,
    };
    if let Some((reads, writes)) = transfer {
        return Some(Operation::A64 {
            word,
            registers: [Some(register(word)), None, None, None],
            reads,
            writes,
        });
    }
    if let Some(operation) = cache::decode(word, pc).or_else(|| barrier::decode(word)) {
        return Some(operation);
    }
    let (registers, reads, writes) = match word & !31 {
        0xd53b_42a0 => ([Some(register(word)), None, None, None], 0, 1),
        0xd51b_42a0 => ([Some(register(word)), None, None, None], 1, 0),
        _ if word & !0xf00 == 0xd503_405f => ([None; 4], 0, 0),
        _ => return None,
    };
    if !features.dit() {
        return Some(Operation::Exit {
            kind: ExitKind::UndefinedInstruction,
            target: Value::Immediate(pc),
            condition: None,
        });
    }
    // MSR immediate 的 CRm 为完整 imm4，架构仅使用 bit0；其余位不是
    // 非法编码。原样保留，并复用后端对 MRS/MSR Rt 的保留寄存器重命名。
    Some(Operation::A64 {
        word,
        registers,
        reads,
        writes,
    })
}
