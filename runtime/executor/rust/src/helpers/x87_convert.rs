//! x87 80 位与单/双精度浮点、16/32/64 位整数及 FRNDINT 的精确格式转换。
use super::{
    x87::{EXC_DE, EXC_IE, EXC_OE, EXC_PE, EXC_UE, Ext80},
    x87_arith::{Class, classify, normalize},
};

pub(crate) fn from_f32_bits(raw: u32) -> (Ext80, u32) {
    let sign_bit = ((raw >> 31) as u16) << 15;
    let exp = (raw >> 23) & 0xff;
    let frac = u64::from(raw & 0x007f_ffff);
    if exp == 0 {
        if frac == 0 {
            return (
                Ext80 {
                    sig: 0,
                    exp: sign_bit,
                },
                0,
            );
        }
        let lz = (frac as u32).leading_zeros();
        let sig = frac << (lz + 32);
        let ext_exp = ((31 - lz) + 16234) as u16;
        return (
            Ext80 {
                sig,
                exp: sign_bit | ext_exp,
            },
            EXC_DE,
        );
    }
    if exp == 0xff {
        let mut sig = (0x0080_0000 | frac) << 40;
        let mut exc = 0;
        if frac != 0 && sig & (1u64 << 62) == 0 {
            exc = EXC_IE;
            sig |= 1u64 << 62;
        }
        return (
            Ext80 {
                sig,
                exp: sign_bit | 0x7fff,
            },
            exc,
        );
    }
    let sig = (0x0080_0000 | frac) << 40;
    let ext_exp = (exp + 16256) as u16;
    (
        Ext80 {
            sig,
            exp: sign_bit | ext_exp,
        },
        0,
    )
}

pub(crate) fn from_f64_bits(raw: u64) -> (Ext80, u32) {
    let sign_bit = ((raw >> 63) as u16) << 15;
    let exp = ((raw >> 52) & 0x7ff) as u32;
    let frac = raw & 0x000f_ffff_ffff_ffff;
    if exp == 0 {
        if frac == 0 {
            return (
                Ext80 {
                    sig: 0,
                    exp: sign_bit,
                },
                0,
            );
        }
        let lz = frac.leading_zeros();
        let sig = frac << lz;
        let ext_exp = ((63 - lz) + 15309) as u16;
        return (
            Ext80 {
                sig,
                exp: sign_bit | ext_exp,
            },
            EXC_DE,
        );
    }
    if exp == 0x7ff {
        let mut sig = (0x0010_0000_0000_0000 | frac) << 11;
        let mut exc = 0;
        if frac != 0 && sig & (1u64 << 62) == 0 {
            exc = EXC_IE;
            sig |= 1u64 << 62;
        }
        return (
            Ext80 {
                sig,
                exp: sign_bit | 0x7fff,
            },
            exc,
        );
    }
    let sig = (0x0010_0000_0000_0000 | frac) << 11;
    let ext_exp = (exp + 15360) as u16;
    (
        Ext80 {
            sig,
            exp: sign_bit | ext_exp,
        },
        0,
    )
}

pub(crate) fn from_ext80_raw(mut sig: u64, exp: u16) -> (Ext80, u32) {
    let e = exp & 0x7fff;
    let mut exc = 0;
    if e == 0 && sig != 0 {
        exc |= EXC_DE;
    } else if e == 0x7fff && (sig & (1u64 << 62)) == 0 && (sig & 0x3fff_ffff_ffff_ffff) != 0 {
        exc |= EXC_IE;
        sig |= 1u64 << 62;
    }
    (Ext80 { sig, exp }, exc)
}

pub(crate) fn from_i64(value: i64) -> Ext80 {
    if value == 0 {
        return Ext80 { sig: 0, exp: 0 };
    }
    let mag = value.unsigned_abs();
    let highest = 63 - mag.leading_zeros();
    let sig = mag << (63 - highest);
    let exp = (16383 + highest) as u16 | if value < 0 { 0x8000 } else { 0 };
    Ext80 { sig, exp }
}

fn round_component(mut q: u64, rem: u64, shift: u32, rc: u64, negative: bool) -> u64 {
    let inexact = rem != 0;
    let inc = match rc {
        0 => {
            if shift > 64 {
                false
            } else {
                let half = if shift == 64 {
                    1u64 << 63
                } else {
                    1u64 << (shift - 1)
                };
                rem > half || (rem == half && q & 1 != 0)
            }
        }
        1 => negative && inexact,
        2 => !negative && inexact,
        _ => false,
    };
    if inc {
        q = q.wrapping_add(1);
    }
    q
}

fn narrow_overflow(
    sign: u64,
    rc: u64,
    negative: bool,
    precision: u32,
    maximum: i64,
    bias: i64,
) -> (u64, u32) {
    let to_inf = rc == 0 || (rc == 1 && negative) || (rc == 2 && !negative);
    let raw = if to_inf {
        sign | (((maximum + bias + 1) as u64) << (precision - 1))
    } else {
        sign | (((maximum + bias) as u64) << (precision - 1)) | ((1u64 << (precision - 1)) - 1)
    };
    (raw, EXC_OE | EXC_PE)
}

pub(crate) fn to_narrow(v: Ext80, single: bool, rc: u64) -> (u64, u32) {
    let (precision, minimum, maximum, bias) = if single {
        (24u32, -126i64, 127i64, 127i64)
    } else {
        (53u32, -1022i64, 1023i64, 1023i64)
    };
    let negative = v.sign();
    let sign = u64::from(negative) << if single { 31 } else { 63 };
    let e = v.biased_exp();
    let inf = sign | (((maximum + bias + 1) as u64) << (precision - 1));
    if e == 0x7fff {
        if v.sig == (1u64 << 63) {
            return (inf, 0);
        }
        let shift = 64 - precision;
        let mut frac = (v.sig >> shift) & ((1u64 << (precision - 1)) - 1);
        if frac == 0 {
            frac = 1;
        }
        let mut exc = 0;
        if v.sig & (1u64 << 62) == 0 {
            exc = EXC_IE;
            frac |= 1u64 << (precision - 2);
        }
        return (inf | frac, exc);
    }
    if e == 0 && v.sig == 0 {
        return (sign, 0);
    }
    let mut exp = i64::from(if e == 0 { 1 } else { e }) - 16383;
    if exp > maximum {
        return narrow_overflow(sign, rc, negative, precision, maximum, bias);
    }
    if exp >= minimum {
        let shift = 64 - precision;
        let rem = v.sig & ((1u64 << shift) - 1);
        let mut q = round_component(v.sig >> shift, rem, shift, rc, negative);
        if q == (1u64 << precision) {
            q >>= 1;
            exp += 1;
        }
        if exp > maximum {
            return narrow_overflow(sign, rc, negative, precision, maximum, bias);
        }
        let raw = sign
            | (((exp + bias) as u64) << (precision - 1))
            | (q & ((1u64 << (precision - 1)) - 1));
        return (raw, if rem != 0 { EXC_PE } else { 0 });
    }
    let shift = (64 + minimum - i64::from(precision) - exp) as u32;
    let (q0, rem) = if shift >= 64 {
        (0u64, v.sig)
    } else {
        (v.sig >> shift, v.sig & ((1u64 << shift) - 1))
    };
    let q = round_component(q0, rem, shift, rc, negative);
    let min_normal = 1u64 << (precision - 1);
    let exc = if rem != 0 { EXC_PE } else { 0 };
    if q == min_normal {
        (sign | min_normal, exc)
    } else {
        (sign | q, exc | if rem != 0 { EXC_UE } else { 0 })
    }
}

pub(crate) fn to_integer(v: Ext80, bits: u32, rc: u64) -> (u64, u32) {
    let indefinite = 1u64 << (bits - 1);
    let e = v.biased_exp();
    if e == 0x7fff {
        return (indefinite, EXC_IE);
    }
    if e == 0 && v.sig == 0 {
        return (0, 0);
    }
    let negative = v.sign();
    let exp = i64::from(if e == 0 { 1 } else { e }) - 16383;
    if exp > 63 {
        return (indefinite, EXC_IE);
    }
    let (mut q, inexact, inc) = if exp < 0 {
        let inc = match rc {
            0 => exp == -1 && v.sig > (1u64 << 63),
            1 => negative,
            2 => !negative,
            _ => false,
        };
        (0u64, true, inc)
    } else if exp == 63 {
        (v.sig, false, false)
    } else {
        let shift = (63 - exp) as u32;
        let q0 = v.sig >> shift;
        let rem = v.sig & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        let inc = rem != 0
            && match rc {
                0 => rem > half || (rem == half && q0 & 1 != 0),
                1 => negative,
                2 => !negative,
                _ => false,
            };
        (q0, rem != 0, inc)
    };
    if inc {
        let (next, overflow) = q.overflowing_add(1);
        if overflow {
            return (indefinite, EXC_IE);
        }
        q = next;
    }
    let limit = if negative {
        1u64 << (bits - 1)
    } else {
        (1u64 << (bits - 1)) - 1
    };
    if q > limit {
        return (indefinite, EXC_IE);
    }
    let raw = if negative { q.wrapping_neg() } else { q };
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    (raw & mask, if inexact { EXC_PE } else { 0 })
}

pub(crate) fn round_integral(src: Ext80, fcw: u16, pending: &mut u32) -> (Ext80, bool) {
    match classify(src) {
        Class::QNaN | Class::Zero | Class::Infinity => return (src, false),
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
        Class::Finite => {}
    }
    let (sign, exp, sig) = normalize(src, pending);
    let sign_bit = (sign as u16) << 15;
    if exp >= 63 {
        return (
            Ext80 {
                sig,
                exp: ((exp + 16383) as u16) | sign_bit,
            },
            false,
        );
    }
    let rc = (fcw >> 10) & 3;
    if exp < 0 {
        *pending |= EXC_PE;
        let to_one = match rc {
            0 => exp == -1 && sig > (1u64 << 63),
            1 => sign,
            2 => !sign,
            _ => false,
        };
        return if to_one {
            (
                Ext80 {
                    sig: 1u64 << 63,
                    exp: 16383 | sign_bit,
                },
                true,
            )
        } else {
            (
                Ext80 {
                    sig: 0,
                    exp: sign_bit,
                },
                false,
            )
        };
    }
    let shift = (63 - exp) as u32;
    let mut whole = sig >> shift;
    let frac = sig & ((1u64 << shift) - 1);
    if frac != 0 {
        *pending |= EXC_PE;
    }
    let half = 1u64 << (shift - 1);
    let inc = frac != 0
        && match rc {
            0 => frac > half || (frac == half && whole & 1 != 0),
            1 => sign,
            2 => !sign,
            _ => false,
        };
    if inc {
        whole += 1;
    }
    if whole == 0 {
        return (
            Ext80 {
                sig: 0,
                exp: sign_bit,
            },
            inc,
        );
    }
    let lz = whole.leading_zeros();
    (
        Ext80 {
            sig: whole << lz,
            exp: ((16446 - lz) as u16) | sign_bit,
        },
        inc,
    )
}
