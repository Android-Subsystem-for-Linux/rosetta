use crate::ir::RotateKind;

pub(super) fn rotate(
    kind: RotateKind,
    width: usize,
    left: u64,
    count: u64,
    flags: u64,
) -> (u64, u64) {
    let bits = (width * 8) as u32;
    let raw = (count & if bits == 64 { 63 } else { 31 }) as u32;
    if raw == 0 {
        // 32 位寄存器目的即使计数为零也清高半部；窄宽度保持合并。
        return (if bits == 32 { left & 0xffff_ffff } else { left }, flags);
    }
    let carry_form = matches!(kind, RotateKind::CarryLeft | RotateKind::CarryRight);
    let count = if carry_form && bits < 32 {
        raw % (bits + 1)
    } else if !carry_form && bits < 32 {
        raw % bits
    } else {
        raw
    };
    if carry_form && count == 0 {
        return (left, flags);
    }
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let source = left & mask;
    let old_cf = flags & 1;
    let result = match kind {
        RotateKind::Left => {
            if count == 0 {
                source
            } else {
                ((source << count) | (source >> (bits - count))) & mask
            }
        }
        RotateKind::Right => {
            if count == 0 {
                source
            } else {
                ((source >> count) | (source << (bits - count))) & mask
            }
        }
        RotateKind::CarryLeft => {
            let mut result = (source << count) & mask;
            if count > 1 {
                result |= source >> (bits + 1 - count);
            }
            result |= old_cf << (count - 1);
            result & mask
        }
        RotateKind::CarryRight => {
            let mut result = source >> count;
            if count > 1 {
                result |= source << (bits + 1 - count);
            }
            result |= old_cf << (bits - count);
            result & mask
        }
    };
    let carry = match kind {
        RotateKind::Left => result & 1,
        RotateKind::Right => (result >> (bits - 1)) & 1,
        RotateKind::CarryLeft => (source >> (bits - count)) & 1,
        RotateKind::CarryRight => (source >> (count - 1)) & 1,
    };
    let overflow = if raw != 1 {
        0
    } else {
        match kind {
            RotateKind::Left | RotateKind::CarryLeft => ((result >> (bits - 1)) & 1) ^ carry,
            RotateKind::Right | RotateKind::CarryRight => {
                ((result >> (bits - 1)) ^ (result >> (bits - 2))) & 1
            }
        }
    };
    let updated = (flags & !0x801) | carry | (overflow << 11);
    let result = if width < 4 {
        (left & !mask) | result
    } else if width == 4 {
        result as u32 as u64
    } else {
        result
    };
    (result, updated)
}
