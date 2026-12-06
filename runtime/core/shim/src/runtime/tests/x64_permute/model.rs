use crate::ir::BitPermuteKind;

pub(super) fn permute(kind: BitPermuteKind, width: usize, source: u64, mask: u64) -> u64 {
    let bits = width * 8;
    let width_mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let mask = mask & width_mask;
    let source = source & width_mask;
    let mut result = 0;
    let mut index = 0;
    for bit in 0..bits {
        if mask & (1u64 << bit) == 0 {
            continue;
        }
        let value = match kind {
            BitPermuteKind::Deposit => (source >> index) & 1,
            BitPermuteKind::Extract => (source >> bit) & 1,
        };
        let position = match kind {
            BitPermuteKind::Deposit => bit,
            BitPermuteKind::Extract => index,
        };
        result |= value << position;
        index += 1;
    }
    result
}
