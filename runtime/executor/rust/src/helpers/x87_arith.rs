//! 纯 Rust `u128` 80 位 x87 算术核心（加减乘除、开方、精度控制与 4 模式精确舍入）。
use super::x87::{EXC_DE, EXC_IE, EXC_OE, EXC_PE, EXC_UE, EXC_ZE, Ext80};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    Finite,
    Zero,
    Infinity,
    QNaN,
    SNaN,
}

pub(super) fn classify(v: Ext80) -> Class {
    match v.biased_exp() {
        0x7fff if v.sig == (1u64 << 63) => Class::Infinity,
        0x7fff if v.sig & (1u64 << 62) != 0 => Class::QNaN,
        0x7fff => Class::SNaN,
        _ if v.sig == 0 => Class::Zero,
        _ => Class::Finite,
    }
}

pub(super) fn normalize(v: Ext80, pending: &mut u32) -> (bool, i64, u64) {
    let sign = v.sign();
    let mut biased = i64::from(v.biased_exp());
    if biased == 0 {
        *pending |= EXC_DE;
        biased = 1;
    }
    let lz = v.sig.leading_zeros();
    let sig = if lz < 64 { v.sig << lz } else { 0 };
    (sign, biased - 16383 - i64::from(lz), sig)
}

fn shift_right_sticky(val: u128, shift: u64) -> u128 {
    if shift == 0 {
        val
    } else if shift >= 128 {
        u128::from(val != 0)
    } else {
        let s = shift as u32;
        let lost = val & ((1u128 << s) - 1);
        (val >> s) | u128::from(lost != 0)
    }
}

const fn infinity(sign: bool) -> Ext80 {
    Ext80 {
        sig: 1u64 << 63,
        exp: 0x7fff | ((sign as u16) << 15),
    }
}

const fn zero(sign: bool) -> Ext80 {
    Ext80 {
        sig: 0,
        exp: (sign as u16) << 15,
    }
}

fn invalid(pending: &mut u32) -> (Ext80, bool) {
    *pending |= EXC_IE;
    (Ext80::QNAN, false)
}

fn resolve_binary_nan(
    left: Ext80,
    right: Ext80,
    lc: Class,
    rc: Class,
    pending: &mut u32,
) -> Option<(Ext80, bool)> {
    if !matches!(lc, Class::QNaN | Class::SNaN) && !matches!(rc, Class::QNaN | Class::SNaN) {
        return None;
    }
    if lc == Class::SNaN || rc == Class::SNaN {
        *pending |= EXC_IE;
    }
    let mut chosen = if lc == Class::SNaN {
        left
    } else if rc == Class::SNaN {
        right
    } else if lc == Class::QNaN {
        left
    } else {
        right
    };
    chosen.sig |= 1u64 << 62;
    Some((chosen, false))
}

fn overflow(sign: bool, rc: u16, shift: u32, c1: bool, pending: &mut u32) -> (Ext80, bool) {
    *pending |= EXC_OE | EXC_PE;
    let to_inf = rc == 0 || (rc == 1 && sign) || (rc == 2 && !sign);
    let val = if to_inf {
        infinity(sign)
    } else {
        Ext80 {
            sig: u64::MAX << shift,
            exp: 0x7ffe | ((sign as u16) << 15),
        }
    };
    (val, c1)
}

pub(crate) fn round_and_pack(
    sign: bool,
    mut exp: i64,
    mut sig128: u128,
    fcw: u16,
    pending: &mut u32,
) -> (Ext80, bool) {
    let rc = (fcw >> 10) & 3;
    let (precision, shift): (u32, u32) = match (fcw >> 8) & 3 {
        0 => (24, 40),
        2 => (53, 11),
        _ => (64, 0),
    };
    if exp > 16383 {
        return overflow(sign, rc, shift, false, pending);
    }
    let subnormal = exp < -16382;
    if subnormal {
        sig128 = shift_right_sticky(sig128, (-16382 - exp) as u64);
    }
    let hi = (sig128 >> 64) as u64;
    let lo = sig128 as u64;
    let (mut mant, guard, sticky) = if shift == 0 {
        (hi, (lo >> 63) != 0, (lo & 0x7fff_ffff_ffff_ffff) != 0)
    } else {
        let g = ((hi >> (shift - 1)) & 1) != 0;
        let s = ((hi & ((1u64 << (shift - 1)) - 1)) != 0) || (lo != 0);
        (hi >> shift, g, s)
    };
    let inexact = guard || sticky;
    if inexact {
        *pending |= EXC_PE;
    }
    let inc = match rc {
        0 => guard && (sticky || (mant & 1 != 0)),
        1 => sign && inexact,
        2 => !sign && inexact,
        _ => false,
    };
    if inc {
        mant = mant.wrapping_add(1);
    }
    let c1 = inc;
    let sign_bit = (sign as u16) << 15;
    if subnormal {
        let sig = mant << shift;
        if sig >> 63 != 0 {
            return (
                Ext80 {
                    sig,
                    exp: 1 | sign_bit,
                },
                c1,
            );
        }
        if inexact {
            *pending |= EXC_UE;
        }
        return (Ext80 { sig, exp: sign_bit }, c1);
    }
    if (precision == 64 && mant == 0) || (precision < 64 && mant == (1u64 << precision)) {
        mant = if precision == 64 {
            1u64 << 63
        } else {
            mant >> 1
        };
        exp += 1;
    }
    if exp > 16383 {
        return overflow(sign, rc, shift, c1, pending);
    }
    let packed = Ext80 {
        sig: mant << shift,
        exp: ((exp + 16383) as u16) | sign_bit,
    };
    (packed, c1)
}

fn add(
    left: Ext80,
    right: Ext80,
    lc: Class,
    rc: Class,
    fcw: u16,
    pending: &mut u32,
) -> (Ext80, bool) {
    let round_mode = (fcw >> 10) & 3;
    match (lc, rc) {
        (Class::Infinity, Class::Infinity) => {
            if left.sign() != right.sign() {
                invalid(pending)
            } else {
                (infinity(left.sign()), false)
            }
        }
        (Class::Infinity, _) => (infinity(left.sign()), false),
        (_, Class::Infinity) => (infinity(right.sign()), false),
        (Class::Zero, Class::Zero) => {
            let s = if left.sign() == right.sign() {
                left.sign()
            } else {
                round_mode == 1
            };
            (zero(s), false)
        }
        (Class::Zero, _) => {
            let (s, e, m) = normalize(right, pending);
            round_and_pack(s, e, u128::from(m) << 64, fcw, pending)
        }
        (_, Class::Zero) => {
            let (s, e, m) = normalize(left, pending);
            round_and_pack(s, e, u128::from(m) << 64, fcw, pending)
        }
        _ => {
            let (mut s1, mut e1, mut m1) = normalize(left, pending);
            let (mut s2, mut e2, mut m2) = normalize(right, pending);
            if e1 < e2 {
                core::mem::swap(&mut s1, &mut s2);
                core::mem::swap(&mut e1, &mut e2);
                core::mem::swap(&mut m1, &mut m2);
            }
            let a = u128::from(m1) << 64;
            let b = shift_right_sticky(u128::from(m2) << 64, (e1 - e2) as u64);
            if s1 == s2 {
                let (mut sum, carry) = a.overflowing_add(b);
                if carry {
                    sum = (1u128 << 127) | (sum >> 1) | (sum & 1);
                    e1 += 1;
                }
                round_and_pack(s1, e1, sum, fcw, pending)
            } else if a == b {
                (zero(round_mode == 1), false)
            } else {
                let (sign, mut diff) = if a > b { (s1, a - b) } else { (s2, b - a) };
                let lz = diff.leading_zeros();
                diff <<= lz;
                e1 -= i64::from(lz);
                round_and_pack(sign, e1, diff, fcw, pending)
            }
        }
    }
}

fn mul(
    left: Ext80,
    right: Ext80,
    lc: Class,
    rc: Class,
    fcw: u16,
    pending: &mut u32,
) -> (Ext80, bool) {
    let sign = left.sign() ^ right.sign();
    match (lc, rc) {
        (Class::Infinity, Class::Zero) | (Class::Zero, Class::Infinity) => invalid(pending),
        (Class::Infinity, _) | (_, Class::Infinity) => (infinity(sign), false),
        (Class::Zero, _) | (_, Class::Zero) => (zero(sign), false),
        _ => {
            let (_, e1, m1) = normalize(left, pending);
            let (_, e2, m2) = normalize(right, pending);
            let mut exp = e1 + e2;
            let mut prod = u128::from(m1) * u128::from(m2);
            if prod >> 127 != 0 {
                exp += 1;
            } else {
                prod <<= 1;
            }
            round_and_pack(sign, exp, prod, fcw, pending)
        }
    }
}

fn div(
    left: Ext80,
    right: Ext80,
    lc: Class,
    rc: Class,
    fcw: u16,
    pending: &mut u32,
) -> (Ext80, bool) {
    let sign = left.sign() ^ right.sign();
    match (lc, rc) {
        (Class::Infinity, Class::Infinity) | (Class::Zero, Class::Zero) => invalid(pending),
        (Class::Infinity, _) => (infinity(sign), false),
        (_, Class::Infinity) | (Class::Zero, _) => (zero(sign), false),
        (_, Class::Zero) => {
            *pending |= EXC_ZE;
            (infinity(sign), false)
        }
        _ => {
            let (_, e1, m1) = normalize(left, pending);
            let (_, e2, m2) = normalize(right, pending);
            let mut exp = e1 - e2;
            let num = if m1 >= m2 {
                u128::from(m1 - m2)
            } else {
                exp -= 1;
                (u128::from(m1) << 1) - u128::from(m2)
            };
            let d = u128::from(m2);
            let t1 = num << 63;
            let q1 = t1 / d;
            let t2 = (t1 % d) << 64;
            let q2 = t2 / d;
            let rem = t2 % d;
            let quotient = (1u128 << 127) | (q1 << 64) | q2 | u128::from(rem != 0);
            round_and_pack(sign, exp, quotient, fcw, pending)
        }
    }
}

pub(crate) fn binary(
    op: u8,
    left: Ext80,
    mut right: Ext80,
    fcw: u16,
    pending: &mut u32,
) -> (Ext80, bool) {
    let lc = classify(left);
    let rc = classify(right);
    if let Some(nan) = resolve_binary_nan(left, right, lc, rc, pending) {
        return nan;
    }
    if matches!(op, 1 | 2) {
        right.exp ^= 0x8000;
    }
    match op {
        0..=2 => add(left, right, lc, rc, fcw, pending),
        3 => mul(left, right, lc, rc, fcw, pending),
        _ => div(left, right, lc, rc, fcw, pending),
    }
}

pub(crate) fn sqrt(src: Ext80, fcw: u16, pending: &mut u32) -> (Ext80, bool) {
    match classify(src) {
        Class::QNaN | Class::Zero => return (src, false),
        Class::SNaN => {
            *pending |= EXC_IE;
            return (
                Ext80 {
                    sig: src.sig | (1u64 << 62),
                    exp: src.exp,
                },
                false,
            );
        }
        Class::Infinity => {
            return if src.sign() {
                invalid(pending)
            } else {
                (src, false)
            };
        }
        Class::Finite if src.sign() => return invalid(pending),
        Class::Finite => {}
    }
    let (_, mut exp, m) = normalize(src, pending);
    let odd = exp & 1 != 0;
    if odd {
        exp -= 1;
    }
    let out_exp = exp >> 1;
    let mut rem = 0u128;
    let mut root = 0u128;
    for step in 0..65u32 {
        let pair = if odd {
            let bit_pos = 64i32 - (step as i32) * 2 - 2;
            if bit_pos >= 0 {
                (m >> (bit_pos as u32)) & 3
            } else {
                0
            }
        } else {
            let bit_pos = 63i32 - (step as i32) * 2;
            if bit_pos >= 0 {
                (m >> (bit_pos as u32)) & 3
            } else if bit_pos == -1 {
                (m & 1) << 1
            } else {
                0
            }
        };
        rem = (rem << 2) | u128::from(pair);
        let trial = (root << 2) | 1;
        root <<= 1;
        if rem >= trial {
            rem -= trial;
            root |= 1;
        }
    }
    let sig_hi = (root >> 1) as u64;
    let round_bit = (root & 1) as u64;
    let sig128 = (u128::from(sig_hi) << 64) | (u128::from(round_bit) << 63) | u128::from(rem != 0);
    round_and_pack(false, out_exp, sig128, fcw, pending)
}
