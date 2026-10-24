use crate::ir::DivideKind;

#[derive(Clone, Copy, Debug)]
pub(super) struct Division {
    pub quotient: u64,
    pub remainder: u64,
}

pub(super) fn divide(
    kind: DivideKind,
    width: usize,
    low: u64,
    high: u64,
    divisor: u64,
) -> Option<Division> {
    let bits = width * 8;
    let mask = if bits == 64 {
        u64::MAX as u128
    } else {
        (1u128 << bits) - 1
    };
    let dividend = if width == 1 {
        u128::from(low & 0xffff)
    } else {
        ((u128::from(high) & mask) << bits) | (u128::from(low) & mask)
    };
    match kind {
        DivideKind::Unsigned => {
            let divisor = u128::from(divisor) & mask;
            if divisor == 0 {
                return None;
            }
            let quotient = dividend / divisor;
            if quotient > mask {
                return None;
            }
            let remainder = dividend % divisor;
            Some(Division {
                quotient: quotient as u64,
                remainder: remainder as u64,
            })
        }
        DivideKind::Signed => {
            let dividend = signed(dividend, bits * 2);
            let divisor = signed(u128::from(divisor) & mask, bits);
            let quotient = dividend.checked_div(divisor)?;
            let minimum = -(1i128 << (bits - 1));
            let maximum = (1i128 << (bits - 1)) - 1;
            if quotient < minimum || quotient > maximum {
                return None;
            }
            let remainder = dividend.checked_rem(divisor)?;
            Some(Division {
                quotient: quotient as u64,
                remainder: remainder as u64,
            })
        }
    }
}

fn signed(value: u128, bits: usize) -> i128 {
    if bits == 128 {
        value as i128
    } else {
        let sign = 1u128 << (bits - 1);
        ((value ^ sign).wrapping_sub(sign)) as i128
    }
}
