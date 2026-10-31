use super::super::register;
use crate::ir::{CacheOp, ExitKind, Operation, Value};

pub(super) fn decode(word: u32, pc: u64) -> Option<Operation> {
    let kind = match word & !31 {
        0xd50b_7b20 => CacheOp::CleanToPou,
        0xd50b_7a20 => CacheOp::CleanToPoc,
        0xd50b_7e20 => CacheOp::CleanInvalidateToPoc,
        0xd50b_7420 => CacheOp::Zero,
        0xd50b_7520 => CacheOp::InvalidateInstruction,
        // CTR/DCZID 提供真实 __clear_cache/memset 所需的 line/block 几何；
        // 后端清除 CTR 的 DIC，代码修改须经 IC 声明。
        0xd53b_0020 | 0xd53b_00e0 => {
            return Some(Operation::A64 {
                word,
                registers: [Some(register(word)), None, None, None],
                reads: 0,
                writes: 1,
            });
        }
        // IC IALLU/IALLUIS 恒为 privileged；EL0 不得借此清宿主全局 I-cache。
        0xd508_7500 | 0xd508_7100 => {
            return Some(Operation::Exit {
                kind: ExitKind::UndefinedInstruction,
                target: Value::Immediate(pc),
                condition: None,
            });
        }
        _ => return None,
    };
    Some(Operation::Cache {
        kind,
        address: register(word),
    })
}
