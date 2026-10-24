use crate::ir::MultiplyKind;

#[derive(Clone, Copy, Debug)]
pub(super) struct Product {
    pub high: u64,
    pub low: u64,
    pub flags: u64,
}

pub(super) fn multiply(
    kind: MultiplyKind,
    width: usize,
    left: u64,
    right: u64,
    flags: u64,
) -> Product {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let (high, low, overflow) = match kind {
        MultiplyKind::Unsigned => {
            let full = u128::from(left) & mask;
            let full = full * (u128::from(right) & mask);
            let high = (full >> bits) as u64;
            let low = (full & mask) as u64;
            (high, low, high != 0)
        }
        MultiplyKind::Signed => {
            let full = signed(left, bits) * signed(right, bits);
            let high = (full >> bits) as u64;
            let low = (full as u128 & mask) as u64;
            let overflow = full != signed(low, bits);
            (high, low, overflow)
        }
    };
    let sign = 1u64 << (bits - 1);
    let mut flags = flags & !0x8d5;
    flags |= u64::from(overflow);
    flags |= u64::from(overflow) << 11;
    flags |= u64::from(low == 0) << 6;
    flags |= u64::from(low & sign != 0) << 7;
    flags |= u64::from((low as u8).count_ones().is_multiple_of(2)) << 2;
    Product { high, low, flags }
}

fn signed(value: u64, bits: usize) -> i128 {
    let sign = 1u64 << (bits - 1);
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let value = value & mask;
    i128::from(((value ^ sign).wrapping_sub(sign)) as i64)
}
