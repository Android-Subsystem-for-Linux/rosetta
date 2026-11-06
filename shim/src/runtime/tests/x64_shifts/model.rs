use crate::ir::ShiftKind;

pub(super) fn shift(
    kind: ShiftKind,
    left: u64,
    count: u64,
    width: usize,
    flags: u64,
) -> (u64, u64) {
    let bits = width * 8;
    let count = (count & if bits == 64 { 63 } else { 31 }) as u32;
    if count == 0 {
        // 32 位寄存器目的即使计数为零也清高半部；窄宽度保持合并。
        return (if width == 4 { left & 0xffff_ffff } else { left }, flags);
    }
    let mask = mask(width);
    let sign = 1u64 << (bits - 1);
    let (result, carry) = match kind {
        ShiftKind::Left => {
            let result = if count as usize >= bits {
                0
            } else {
                (left << count) & mask
            };
            let carry = count as usize <= bits && (left >> (bits as u32 - count)) & 1 != 0u64;
            (result, carry)
        }
        ShiftKind::Right => {
            let result = if count as usize >= bits {
                0
            } else {
                (left & mask) >> count
            };
            let carry = count as usize <= bits && ((left & mask) >> (count - 1)) & 1 != 0u64;
            (result, carry)
        }
        ShiftKind::Arithmetic => {
            let signed = (((left & mask) ^ sign).wrapping_sub(sign)) as i64;
            let result = if count as usize >= bits {
                if signed < 0 { mask } else { 0 }
            } else {
                ((signed >> count) as u64) & mask
            };
            let carry = if count as usize >= bits {
                signed < 0
            } else {
                ((left & mask) >> (count - 1)) & 1 != 0
            };
            (result, carry)
        }
    };
    let overflow = if count != 1 {
        false
    } else {
        match kind {
            ShiftKind::Left => (result & sign != 0) ^ carry,
            ShiftKind::Right => left & sign != 0,
            ShiftKind::Arithmetic => false,
        }
    };
    let mut updated = flags & !0x8d5;
    updated |= u64::from(carry);
    updated |= u64::from(result == 0) << 6;
    updated |= u64::from(result & sign != 0) << 7;
    updated |= u64::from((result as u8).count_ones().is_multiple_of(2)) << 2;
    updated |= u64::from(overflow) << 11;
    let result = if width < 4 {
        (left & !mask) | result
    } else {
        result
    };
    (result, updated)
}

pub(super) fn condition(flags: u64, condition: u8) -> bool {
    let bit = |index| flags & (1u64 << index) != 0u64;
    let overflow = bit(11);
    let carry = bit(0);
    let zero = bit(6);
    let sign = bit(7);
    match condition {
        0 => overflow,
        1 => !overflow,
        2 => carry,
        3 => !carry,
        4 => zero,
        5 => !zero,
        6 => carry || zero,
        7 => !carry && !zero,
        8 => sign,
        9 => !sign,
        10 => bit(2),
        11 => !bit(2),
        12 => sign != overflow,
        13 => sign == overflow,
        14 => zero || sign != overflow,
        15 => !zero && sign == overflow,
        _ => unreachable!(),
    }
}

fn mask(width: usize) -> u64 {
    if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    }
}
