use crate::ir::UnaryKind;

pub(super) fn unary(kind: UnaryKind, width: usize, value: u64, flags: u64) -> (u64, u64) {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let value = value & mask;
    if kind == UnaryKind::Not {
        return (!value & mask, flags);
    }
    let sign = 1u64 << (bits - 1);
    let (result, carry, overflow, auxiliary) = match kind {
        UnaryKind::Neg => {
            let result = (0u64.wrapping_sub(value)) & mask;
            (
                result,
                value != 0,
                value == sign,
                (value ^ result) & 16 != 0,
            )
        }
        UnaryKind::Inc => {
            let result = value.wrapping_add(1) & mask;
            (
                result,
                flags & 1 != 0,
                (!(value ^ 1) & (value ^ result) & sign) != 0,
                (value ^ 1 ^ result) & 16 != 0,
            )
        }
        UnaryKind::Dec => {
            let result = value.wrapping_sub(1) & mask;
            (
                result,
                flags & 1 != 0,
                ((value ^ 1) & (value ^ result) & sign) != 0,
                (value ^ 1 ^ result) & 16 != 0,
            )
        }
        UnaryKind::Not => unreachable!(),
    };
    let mut updated = flags & !0x8d5;
    updated |= u64::from(carry);
    updated |= u64::from((result as u8).count_ones().is_multiple_of(2)) << 2;
    updated |= u64::from(auxiliary) << 4;
    updated |= u64::from(result == 0) << 6;
    updated |= u64::from(result & sign != 0) << 7;
    updated |= u64::from(overflow) << 11;
    (result, updated)
}
