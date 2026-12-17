//! x64 64 位 DIV/IDIV 的 128÷64 纯 Rust `u128`/`i128` 长除法冷路径。
use super::HelperContext;
use crate::state::Frame;

pub(crate) fn divide128_unsigned(low: u64, high: u64, divisor: u64) -> Option<(u64, u64)> {
    if divisor == 0 || high >= divisor {
        return None;
    }
    let dividend = (u128::from(high) << 64) | u128::from(low);
    let divisor = u128::from(divisor);
    Some(((dividend / divisor) as u64, (dividend % divisor) as u64))
}

pub(crate) fn divide128_signed(low: u64, high: u64, divisor: u64) -> Option<(u64, u64)> {
    let divisor = i128::from(divisor as i64);
    if divisor == 0 {
        return None;
    }
    let dividend = ((u128::from(high) << 64) | u128::from(low)) as i128;
    let quotient = dividend.checked_div(divisor)?;
    if quotient < i128::from(i64::MIN) || quotient > i128::from(i64::MAX) {
        return None;
    }
    let remainder = dividend.checked_rem(divisor)?;
    Some((quotient as i64 as u64, remainder as i64 as u64))
}

/// 入口：`scratch[0]` = low，`scratch[1]` = divisor，`scratch[2]` = high。
/// 出口：`scratch[0]` = 0(成功) / 1(#DE)，成功时 `scratch[3]` = quotient、`scratch[2]` = remainder。
pub(super) extern "C" fn helper_divide128_unsigned(
    _frame: &mut Frame,
    ctx: &mut HelperContext,
) -> u64 {
    match divide128_unsigned(ctx.scratch[0], ctx.scratch[2], ctx.scratch[1]) {
        Some((quotient, remainder)) => {
            ctx.scratch[0] = 0;
            ctx.scratch[2] = remainder;
            ctx.scratch[3] = quotient;
        }
        None => ctx.scratch[0] = 1,
    }
    0
}

pub(super) extern "C" fn helper_divide128_signed(
    _frame: &mut Frame,
    ctx: &mut HelperContext,
) -> u64 {
    match divide128_signed(ctx.scratch[0], ctx.scratch[2], ctx.scratch[1]) {
        Some((quotient, remainder)) => {
            ctx.scratch[0] = 0;
            ctx.scratch[2] = remainder;
            ctx.scratch[3] = quotient;
        }
        None => ctx.scratch[0] = 1,
    }
    0
}
