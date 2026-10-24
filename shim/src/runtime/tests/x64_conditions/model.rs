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

pub(super) const FLAGS: &[u64] = &[0, 0x202, 0x246, 0x884, 0xa95, 0xed7];

pub(super) fn add_byte_flags(left: u64, right: u64) -> u64 {
    let result = (left + right) & 0xff;
    let mut flags = 0x202;
    if left + right > 0xff {
        flags |= 1;
    }
    if result == 0 {
        flags |= 1 << 6;
    }
    if result & 0x80 != 0 {
        flags |= 1 << 7;
    }
    if result.count_ones() & 1 == 0 {
        flags |= 1 << 2;
    }
    if (left ^ right ^ result) & 0x10 != 0 {
        flags |= 1 << 4;
    }
    if ((!(left ^ right)) & (left ^ result) & 0x80) != 0 {
        flags |= 1 << 11;
    }
    flags
}
