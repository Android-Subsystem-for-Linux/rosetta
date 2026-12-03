//! GPR LDP/STP/LDPSW；寻址与 constrained-unpredictable 策略在译码时确定。

use super::{DecodeError, base, immediate_address, register};
use crate::{ir::*, source::Isa};

pub(super) fn decode(word: u32, pc: u64) -> Result<Option<Operation>, DecodeError> {
    if word & 0x3e00_0000 != 0x2800_0000 {
        return Ok(None);
    }
    let invalid = || DecodeError::Invalid { isa: Isa::A64, pc };
    let unsupported = |detail: &str| DecodeError::Unsupported {
        isa: Isa::A64,
        pc,
        detail: detail.into(),
    };
    let opc = word >> 30;
    let load = word & (1 << 22) != 0;
    let mode = (word >> 23) & 3;
    if opc == 3 || (opc == 1 && mode == 0) {
        return Err(invalid());
    }
    if opc == 1 && !load {
        return Err(unsupported("STGP 的 MTE tag 写入"));
    }
    if mode == 0 {
        return Err(unsupported(if load { "LDNP" } else { "STNP" }));
    }
    let width = if opc == 2 { Width::Double } else { Width::Word };
    let extension = if opc == 1 {
        LoadExtension::Sign(Width::Double)
    } else {
        LoadExtension::Zero
    };
    let registers = [register(word), register(word >> 10)];
    // LDPOVERLAP 对 t==t2 没有排除 ZR。选择允许的 UNDEF，
    // 不能让 host 任选 NOP 后继续无条件提交 scratch 结果。
    if load && registers[0] == registers[1] {
        return Err(invalid());
    }
    let base = base(word >> 5);
    let signed = (((word >> 15) & 127) as i16) << 9 >> 9;
    let offset_bytes = signed << if width == Width::Double { 3 } else { 2 };
    let index = match mode {
        1 => Some(IndexMode::Post),
        2 => None,
        3 => Some(IndexMode::Pre),
        _ => unreachable!("mode 0 handled above"),
    };
    let address = if load && registers.contains(&base) && index.is_some() {
        // WBOVERLAPLD 选择 WBSUPPRESS。SP 不可能等于数据 ZR。
        immediate_address(base, if mode == 1 { 0 } else { offset_bytes }, None)
    } else {
        immediate_address(base, offset_bytes, index)
    };
    Ok(Some(if load {
        Operation::LoadPair {
            destinations: registers,
            address,
            width,
            extension,
        }
    } else {
        // WBOVERLAPST 选择 NONE：两个 source 都读取原值，再写回基址。
        Operation::StorePair {
            sources: registers,
            address,
            width,
        }
    }))
}
