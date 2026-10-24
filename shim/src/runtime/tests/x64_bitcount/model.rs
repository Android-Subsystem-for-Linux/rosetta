use crate::ir::BitCountKind;

pub(super) fn bit_count(
    kind: BitCountKind,
    width: usize,
    source: u64,
    flags: u64,
) -> (u64, u64, bool) {
    let bits = width * 8;
    let source = if bits == 64 {
        source
    } else {
        source & ((1u64 << bits) - 1)
    };
    let (result, write) = match kind {
        BitCountKind::Popcount => (u64::from(source.count_ones()), true),
        BitCountKind::LeadingZero => {
            let result = if source == 0 {
                bits as u64
            } else {
                u64::from(source.leading_zeros() - (64 - bits as u32))
            };
            (result, true)
        }
        BitCountKind::TrailingZero => {
            let result = if source == 0 {
                bits as u64
            } else {
                u64::from(source.trailing_zeros())
            };
            (result, true)
        }
        BitCountKind::ScanForward => {
            let result = if source == 0 {
                bits as u64
            } else {
                u64::from(source.trailing_zeros())
            };
            (result, source != 0)
        }
        BitCountKind::ScanBackward => {
            let result = if source == 0 {
                0
            } else {
                u64::from(63 - source.leading_zeros())
            };
            (result, source != 0)
        }
    };
    let zero = match kind {
        BitCountKind::LeadingZero | BitCountKind::TrailingZero => result == 0,
        _ => source == 0,
    };
    let carry =
        matches!(kind, BitCountKind::LeadingZero | BitCountKind::TrailingZero) && source == 0;
    let (sign, parity) = if kind == BitCountKind::Popcount {
        (false, false)
    } else {
        (
            result & (1u64 << (bits - 1)) != 0,
            (result as u8).count_ones().is_multiple_of(2),
        )
    };
    let mut flags = flags & !0x8d5;
    flags |= u64::from(carry);
    flags |= u64::from(parity) << 2;
    flags |= u64::from(zero) << 6;
    flags |= u64::from(sign) << 7;
    (result, flags, write)
}
