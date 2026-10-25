pub(super) fn add_flags(left: u64, right: u64, width: usize, old: u64) -> u64 {
    let bits = (width * 8) as u32;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let sign = 1u64 << (bits - 1);
    let (a, b) = (left & mask, right & mask);
    let full = u128::from(a) + u128::from(b);
    let result = full as u64 & mask;
    let carry = full > u128::from(mask);
    let overflow = (!(a ^ b) & (a ^ result) & sign) != 0;
    (old & !0x8d5)
        | u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from((a ^ b ^ result) & 16 != 0) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11)
}

pub(super) fn sub_flags(left: u64, right: u64, width: usize, old: u64) -> u64 {
    let bits = (width * 8) as u32;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let sign = 1u64 << (bits - 1);
    let (a, b) = (left & mask, right & mask);
    let result = a.wrapping_sub(b) & mask;
    let carry = a < b;
    let overflow = ((a ^ b) & (a ^ result) & sign) != 0;
    (old & !0x8d5)
        | u64::from(carry)
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from((a ^ b ^ result) & 16 != 0) << 4)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (u64::from(overflow) << 11)
}

pub(super) fn xadd(old: u64, source: u64, width: usize, flags: u64) -> (u64, u64, u64) {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    let result = old.wrapping_add(source) & mask;
    (result, add_flags(old, source, width, flags), old)
}

pub(super) fn cmpxchg(
    expected: u64,
    old: u64,
    source: u64,
    width: usize,
    flags: u64,
) -> (u64, u64) {
    let mask = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (width * 8)) - 1
    };
    let matches = expected & mask == old & mask;
    let destination = if matches { source & mask } else { old & mask };
    (destination, sub_flags(expected, old, width, flags))
}
