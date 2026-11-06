use crate::ir::DoubleShiftKind;

pub(super) fn double_shift(
    kind: DoubleShiftKind,
    width: usize,
    left: u64,
    source: u64,
    count: u64,
    flags: u64,
) -> (u64, u64) {
    let bits = (width * 8) as u32;
    let raw = (count & if bits == 64 { 63 } else { 31 }) as u32;
    if raw == 0 {
        // 32 位寄存器目的即使计数为零也清高半部；16 位保持合并。
        return (if bits == 32 { left & 0xffff_ffff } else { left }, flags);
    }
    // COUNT > SIZE 在 x86 中未定义；本实现明确按 SIZE 夹取。
    let count = raw.min(bits);
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let original = left;
    let (left, source) = (left & mask, source & mask);
    let result = if count == bits {
        source
    } else {
        match kind {
            DoubleShiftKind::Left => ((left << count) | (source >> (bits - count))) & mask,
            DoubleShiftKind::Right => ((left >> count) | (source << (bits - count))) & mask,
        }
    };
    let carry = match kind {
        DoubleShiftKind::Left => (left >> (bits - count)) & 1,
        DoubleShiftKind::Right => (left >> (count - 1)) & 1,
    };
    let sign = 1u64 << (bits - 1);
    let overflow = u64::from(count == 1 && (left ^ result) & sign != 0);
    let flags = (flags & !0x8d5)
        | carry
        | (u64::from((result as u8).count_ones().is_multiple_of(2)) << 2)
        | (u64::from(result == 0) << 6)
        | (u64::from(result & sign != 0) << 7)
        | (overflow << 11);
    let result = if width < 4 {
        (original & !mask) | result
    } else if width == 4 {
        result as u32 as u64
    } else {
        result
    };
    (result, flags)
}
