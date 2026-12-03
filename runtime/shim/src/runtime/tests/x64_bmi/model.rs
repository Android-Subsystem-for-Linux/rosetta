use crate::ir::BmiKind;

pub(super) fn bmi(kind: BmiKind, width: usize, first: u64, source: u64, flags: u64) -> (u64, u64) {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let first = first & mask;
    let source = source & mask;
    let result = match kind {
        BmiKind::Andn => !first & source,
        BmiKind::Blsi => source.isolate_lowest_one(),
        BmiKind::BlsMask => source ^ source.wrapping_sub(1),
        BmiKind::BlsReset => source & source.wrapping_sub(1),
    } & mask;
    let carry = match kind {
        BmiKind::Andn => false,
        BmiKind::Blsi => source != 0,
        BmiKind::BlsMask | BmiKind::BlsReset => source == 0,
    };
    let mut flags = flags & !0x8d5;
    flags |= u64::from(carry);
    flags |= u64::from(result == 0) << 6;
    flags |= u64::from(result & (1u64 << (bits - 1)) != 0) << 7;
    flags |= u64::from((result as u8).count_ones().is_multiple_of(2)) << 2;
    (result, flags)
}
