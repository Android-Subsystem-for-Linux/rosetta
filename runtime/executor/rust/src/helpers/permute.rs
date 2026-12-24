//! BMI2 PDEP / PEXT 纯 Rust 位提取与位沉积。
use super::HelperContext;
use crate::state::Frame;

pub(crate) fn deposit(source: u64, mut mask: u64) -> u64 {
    let mut result = 0u64;
    let mut bit = 1u64;
    while mask != 0 {
        let lowest = mask.isolate_lowest_one();
        if source & bit != 0 {
            result |= lowest;
        }
        bit <<= 1;
        mask &= mask - 1;
    }
    result
}

pub(crate) fn extract(source: u64, mut mask: u64) -> u64 {
    let mut result = 0u64;
    let mut bit = 1u64;
    while mask != 0 {
        let lowest = mask.isolate_lowest_one();
        if source & lowest != 0 {
            result |= bit;
        }
        bit <<= 1;
        mask &= mask - 1;
    }
    result
}

/// `scratch[0]` = source，`scratch[1]` = mask，`scratch[2]` = 0(Deposit) / 1(Extract)。
/// 结果写回 `scratch[2]`（x25），不触碰任何 guest 架构寄存器。
pub(super) extern "C" fn helper_permute(_frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let source = ctx.scratch[0];
    let mask = ctx.scratch[1];
    ctx.scratch[2] = if ctx.scratch[2] == 0 {
        deposit(source, mask)
    } else {
        extract(source, mask)
    };
    0
}
