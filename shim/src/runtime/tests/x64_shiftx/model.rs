use crate::ir::ShiftXKind;

pub(super) fn shiftx(kind: ShiftXKind, width: usize, source: u64, count: u64) -> u64 {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let source = source & mask;
    let count = count & if bits == 64 { 63 } else { 31 };
    match kind {
        ShiftXKind::Left => (source << count) & mask,
        ShiftXKind::Right => source >> count,
        ShiftXKind::Arithmetic => {
            let sign = 1u64 << (bits - 1);
            (((source ^ sign).wrapping_sub(sign)) as i64 >> count) as u64 & mask
        }
        ShiftXKind::RotateRight => {
            if count == 0 {
                source
            } else {
                (source >> count) | (source << (bits as u64 - count)) & mask
            }
        }
    }
}
