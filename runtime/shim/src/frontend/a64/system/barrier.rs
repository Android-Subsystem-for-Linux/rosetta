use crate::ir::{BarrierOp, Operation};

pub(super) fn decode(word: u32) -> Option<Operation> {
    let kind = match word & !0xf00 {
        0xd503_30bf => BarrierOp::Dmb,
        0xd503_309f => BarrierOp::Dsb,
        0xd503_30df => BarrierOp::Isb,
        _ => return None,
    };
    // 保留完整 CRm；保留选项也按架构执行 barrier，不误判为非法指令。
    Some(Operation::Barrier {
        kind,
        option: ((word >> 8) & 15) as u8,
    })
}
