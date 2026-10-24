use crate::ir::CarryBinaryKind;

pub(super) fn carry(
    kind: CarryBinaryKind,
    width: usize,
    left: u64,
    right: u64,
    flags: u64,
) -> (u64, u64) {
    let bits = (width * 8) as u32;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let sign = 1u64 << (bits - 1);
    let (a, b, old_carry) = (left & mask, right & mask, flags & 1);
    let (result, carry, overflow) = match kind {
        CarryBinaryKind::Add => {
            let full = u128::from(a) + u128::from(b) + u128::from(old_carry);
            let result = full as u64 & mask;
            (
                result,
                full > u128::from(mask),
                (!(a ^ b) & (a ^ result) & sign) != 0,
            )
        }
        CarryBinaryKind::Subtract => {
            let result = a.wrapping_sub(b).wrapping_sub(old_carry) & mask;
            (
                result,
                u128::from(a) < u128::from(b) + u128::from(old_carry),
                ((a ^ b) & (a ^ result) & sign) != 0,
            )
        }
    };
    let flags = (flags & !0x8d5)
        | u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from((a ^ b ^ result) & 16 != 0) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11);
    let result = if width < 4 {
        (left & !mask) | result
    } else if width == 4 {
        result as u32 as u64
    } else {
        result
    };
    (result, flags)
}
