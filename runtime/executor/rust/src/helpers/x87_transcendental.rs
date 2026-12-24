//! x87 初等超越函数、部分余数（FPREM/FPREM1）、FSCALE 与 FXTRACT 的纯 Rust Helper 实现。
use super::{
    HelperContext,
    x87::{
        EXC_IE, EXC_OE, EXC_PE, EXC_UE, EXC_ZE, Ext80, STACK_OVERFLOW, TAG_EMPTY, TAG_SPECIAL,
        apply_exceptions, get_tag, pop_status, read_slot, set_c1, set_top, slot_index, write_slot,
    },
    x87_arith::{Class, classify, normalize, round_and_pack},
    x87_convert::{from_f64_bits, from_i64, to_narrow},
};
use crate::{ir::X87Transcendental, state::Frame};

const C0_BIT: u64 = 1 << 24;
const C1_BIT: u64 = 1 << 25;
const C2_BIT: u64 = 1 << 26;
const C3_BIT: u64 = 1 << 30;

pub(crate) const fn encode_transcendental(op: X87Transcendental) -> u64 {
    match op {
        X87Transcendental::Sin => 0,
        X87Transcendental::Cos => 1,
        X87Transcendental::SinCos => 2,
        X87Transcendental::PartialTan => 3,
        X87Transcendental::PartialAtan => 4,
        X87Transcendental::TwoXMinusOne => 5,
        X87Transcendental::YL2X => 6,
        X87Transcendental::YL2XP1 => 7,
        X87Transcendental::Scale => 8,
        X87Transcendental::PartialRemainder => 9,
        X87Transcendental::PartialRemainderIeee => 10,
        X87Transcendental::Extract => 11,
    }
}

fn to_f64(v: Ext80) -> f64 {
    let (bits, _) = to_narrow(v, false, 0);
    f64::from_bits(bits)
}

fn from_f64(v: f64) -> Ext80 {
    from_f64_bits(v.to_bits()).0
}

fn ext80_one() -> Ext80 {
    Ext80 {
        sig: 1u64 << 63,
        exp: 16383,
    }
}

fn ext80_inf(sign: bool) -> Ext80 {
    Ext80 {
        sig: 1u64 << 63,
        exp: 0x7fff | ((sign as u16) << 15),
    }
}

fn ext80_zero(sign: bool) -> Ext80 {
    Ext80 {
        sig: 0,
        exp: (sign as u16) << 15,
    }
}

fn out_of_trig_range(v: Ext80) -> bool {
    v.biased_exp() >= 16383 + 63 && v.biased_exp() < 0x7fff
}

fn commit_single(
    frame: &mut Frame,
    ctx: &mut HelperContext,
    val: Ext80,
    pending: u32,
    clear_c2: bool,
) -> u64 {
    let (mut status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    if clear_c2 {
        status &= !C2_BIT;
    }
    frame.x87_status = status;
    let phys = slot_index(status, 0);
    write_slot(frame, phys, val, val.tag());
    8
}

fn commit_pop_to_st1(frame: &mut Frame, ctx: &mut HelperContext, val: Ext80, pending: u32) -> u64 {
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    let phys = slot_index(status, 1);
    frame.x87_status = status;
    write_slot(frame, phys, val, val.tag());
    frame.x87_status = pop_status(frame.x87_status);
    8
}

fn commit_replace_and_push(
    frame: &mut Frame,
    ctx: &mut HelperContext,
    st1_val: Ext80,
    st0_val: Ext80,
    mut pending: u32,
    clear_c2: bool,
) -> u64 {
    let next_top = (((frame.x87_status >> 27) as usize) + 7) & 7;
    let overflow = (pending >> 8) & 3 == 0 && get_tag(frame.x87_status, next_top) != TAG_EMPTY;
    let (v1, v0) = if overflow {
        pending = (pending & 0x3f) | STACK_OVERFLOW;
        (Ext80::QNAN, Ext80::QNAN)
    } else {
        (st1_val, st0_val)
    };
    let (mut status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    if clear_c2 {
        status &= !C2_BIT;
    }
    let old_top = slot_index(status, 0);
    frame.x87_status = set_top(status, next_top);
    write_slot(
        frame,
        old_top,
        v1,
        if overflow { TAG_SPECIAL } else { v1.tag() },
    );
    write_slot(
        frame,
        next_top,
        v0,
        if overflow { TAG_SPECIAL } else { v0.tag() },
    );
    8
}

pub(super) extern "C" fn helper_x87_transcendental(
    frame: &mut Frame,
    ctx: &mut HelperContext,
) -> u64 {
    match ctx.scratch[0] {
        0 => x87_trig(frame, ctx, false),
        1 => x87_trig(frame, ctx, true),
        2 => x87_sincos(frame, ctx),
        3 => x87_ptan(frame, ctx),
        4 => x87_patan(frame, ctx),
        5 => x87_2xm1(frame, ctx),
        6 => x87_yl2x(frame, ctx, false),
        7 => x87_yl2x(frame, ctx, true),
        8 => x87_scale(frame, ctx),
        9 => x87_prem(frame, ctx, false),
        10 => x87_prem(frame, ctx, true),
        _ => x87_extract(frame, ctx),
    }
}

fn quiet_snan(src: Ext80, pending: &mut u32) -> Ext80 {
    *pending |= EXC_IE;
    Ext80 {
        sig: src.sig | (1u64 << 62),
        exp: src.exp,
    }
}

fn reject_trig_range(frame: &mut Frame, ctx: &mut HelperContext, pending: u32) -> u64 {
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    frame.x87_status = status | C2_BIT;
    8
}

fn x87_trig(frame: &mut Frame, ctx: &mut HelperContext, cosine: bool) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    if out_of_trig_range(src) {
        return reject_trig_range(frame, ctx, pending);
    }
    let res = match classify(src) {
        Class::QNaN => src,
        Class::SNaN => quiet_snan(src, &mut pending),
        Class::Infinity => {
            pending |= EXC_IE;
            Ext80::QNAN
        }
        Class::Zero => {
            if cosine {
                ext80_one()
            } else {
                src
            }
        }
        Class::Finite => {
            let x = to_f64(src);
            from_f64(if cosine { x.cos() } else { x.sin() })
        }
    };
    commit_single(frame, ctx, res, pending, true)
}

fn x87_sincos(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    if out_of_trig_range(src) {
        return reject_trig_range(frame, ctx, pending);
    }
    let (sin_v, cos_v) = match classify(src) {
        Class::QNaN => (src, src),
        Class::SNaN => {
            let q = quiet_snan(src, &mut pending);
            (q, q)
        }
        Class::Infinity => {
            pending |= EXC_IE;
            (Ext80::QNAN, Ext80::QNAN)
        }
        Class::Zero => (src, ext80_one()),
        Class::Finite => {
            let (s, c) = to_f64(src).sin_cos();
            (from_f64(s), from_f64(c))
        }
    };
    commit_replace_and_push(frame, ctx, sin_v, cos_v, pending, true)
}

fn x87_ptan(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    if out_of_trig_range(src) {
        return reject_trig_range(frame, ctx, pending);
    }
    let tan_v = match classify(src) {
        Class::QNaN => src,
        Class::SNaN => quiet_snan(src, &mut pending),
        Class::Infinity => {
            pending |= EXC_IE;
            Ext80::QNAN
        }
        Class::Zero => src,
        Class::Finite => from_f64(to_f64(src).tan()),
    };
    commit_replace_and_push(frame, ctx, tan_v, ext80_one(), pending, true)
}

fn x87_patan(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (x, _, e0) = read_slot(frame, 0);
    let (y, _, e1) = read_slot(frame, 1);
    let mut pending = e0 | e1;
    let res = match (classify(y), classify(x)) {
        (Class::SNaN, _) | (_, Class::SNaN) => {
            pending |= EXC_IE;
            Ext80::QNAN
        }
        (Class::QNaN, _) => y,
        (_, Class::QNaN) => x,
        _ => from_f64(to_f64(y).atan2(to_f64(x))),
    };
    commit_pop_to_st1(frame, ctx, res, pending)
}

fn x87_2xm1(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    let res = match classify(src) {
        Class::QNaN | Class::Zero => src,
        Class::SNaN => quiet_snan(src, &mut pending),
        Class::Infinity => {
            if src.sign() {
                Ext80 {
                    sig: 1u64 << 63,
                    exp: 0x8000 | 16383,
                }
            } else {
                src
            }
        }
        Class::Finite => from_f64((to_f64(src) * core::f64::consts::LN_2).exp_m1()),
    };
    commit_single(frame, ctx, res, pending, false)
}

fn x87_yl2x(frame: &mut Frame, ctx: &mut HelperContext, plus_one: bool) -> u64 {
    let (x, _, e0) = read_slot(frame, 0);
    let (y, _, e1) = read_slot(frame, 1);
    let mut pending = e0 | e1;
    let res = match (classify(y), classify(x)) {
        (Class::SNaN, _) | (_, Class::SNaN) => {
            pending |= EXC_IE;
            Ext80::QNAN
        }
        (Class::QNaN, _) => y,
        (_, Class::QNaN) => x,
        _ => {
            let xf = to_f64(x);
            let yf = to_f64(y);
            let log_val = if (plus_one && xf < -1.0) || (!plus_one && xf < 0.0) {
                pending |= EXC_IE;
                f64::NAN
            } else if (plus_one && xf == -1.0) || (!plus_one && xf == 0.0) {
                if yf == 0.0 {
                    pending |= EXC_IE;
                    f64::NAN
                } else {
                    pending |= EXC_ZE;
                    f64::NEG_INFINITY
                }
            } else if plus_one {
                xf.ln_1p() * core::f64::consts::LOG2_E
            } else {
                xf.log2()
            };
            let prod = if log_val.is_nan() {
                f64::NAN
            } else if (yf == 0.0 && log_val.is_infinite()) || (yf.is_infinite() && log_val == 0.0) {
                pending |= EXC_IE;
                f64::NAN
            } else {
                yf * log_val
            };
            if prod.is_nan() {
                Ext80::QNAN
            } else {
                from_f64(prod)
            }
        }
    };
    commit_pop_to_st1(frame, ctx, res, pending)
}

fn x87_scale(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (x, _, e0) = read_slot(frame, 0);
    let (scale, _, e1) = read_slot(frame, 1);
    let mut pending = e0 | e1;
    let fcw = frame.x87_status as u16;
    let (res, c1) = match (classify(x), classify(scale)) {
        (Class::SNaN, _) | (_, Class::SNaN) => {
            pending |= EXC_IE;
            (Ext80::QNAN, false)
        }
        (Class::QNaN, _) => (x, false),
        (_, Class::QNaN) => (scale, false),
        (Class::Zero, Class::Infinity) if !scale.sign() => {
            pending |= EXC_IE;
            (Ext80::QNAN, false)
        }
        (Class::Infinity, Class::Infinity) if scale.sign() => {
            pending |= EXC_IE;
            (Ext80::QNAN, false)
        }
        (Class::Zero, _) | (Class::Infinity, _) => (x, false),
        (Class::Finite, Class::Infinity) => {
            if scale.sign() {
                pending |= EXC_UE | EXC_PE;
                (ext80_zero(x.sign()), false)
            } else {
                pending |= EXC_OE | EXC_PE;
                (ext80_inf(x.sign()), false)
            }
        }
        (Class::Finite, Class::Zero) => (x, false),
        (Class::Finite, Class::Finite) => {
            let (s_sign, s_exp, s_sig) = normalize(scale, &mut pending);
            let step: i64 = if s_exp < 0 {
                0
            } else if s_exp >= 20 {
                if s_sign { -100_000 } else { 100_000 }
            } else {
                let mag = (s_sig >> (63 - s_exp)) as i64;
                if s_sign { -mag } else { mag }
            };
            let (x_sign, x_exp, x_sig) = normalize(x, &mut pending);
            let target_exp = x_exp.saturating_add(step);
            round_and_pack(
                x_sign,
                target_exp,
                u128::from(x_sig) << 64,
                fcw,
                &mut pending,
            )
        }
    };
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    frame.x87_status = set_c1(status, c1);
    let phys = slot_index(frame.x87_status, 0);
    write_slot(frame, phys, res, res.tag());
    8
}

fn x87_extract(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    let (exp_val, sig_val) = match classify(src) {
        Class::QNaN => (src, src),
        Class::SNaN => {
            let q = quiet_snan(src, &mut pending);
            (q, q)
        }
        Class::Zero => {
            pending |= EXC_ZE;
            (ext80_inf(true), src)
        }
        Class::Infinity => (ext80_inf(false), src),
        Class::Finite => {
            let (sign, exp, sig) = normalize(src, &mut pending);
            let sign_bit = (sign as u16) << 15;
            (
                from_i64(exp),
                Ext80 {
                    sig,
                    exp: 16383 | sign_bit,
                },
            )
        }
    };
    commit_replace_and_push(frame, ctx, exp_val, sig_val, pending, false)
}

fn prem_reduce(num: Ext80, den: Ext80, ieee: bool, fcw: u16, pending: &mut u32) -> (Ext80, u64) {
    let (mut n_sign, n_exp, n_sig) = normalize(num, pending);
    let (_, d_exp, d_sig) = normalize(den, pending);
    let mut rem = u128::from(n_sig);
    let div = u128::from(d_sig);
    let mut q = 0u64;
    let mut exp = n_exp;
    if n_exp >= d_exp {
        for _ in 0..=(n_exp - d_exp) as u64 {
            q = q.wrapping_shl(1);
            if rem >= div {
                rem -= div;
                q |= 1;
            }
            rem <<= 1;
        }
        rem >>= 1;
        exp = d_exp;
    }
    if ieee && rem != 0 {
        let round_up = if n_exp < d_exp {
            d_exp - n_exp == 1 && (rem > div || (rem == div && (q & 1) != 0))
        } else {
            let doubled = rem << 1;
            doubled > div || (doubled == div && (q & 1) != 0)
        };
        if round_up {
            if n_exp < d_exp {
                rem = (div << 1) - rem;
                exp = d_exp - 1;
            } else {
                rem = div - rem;
                exp = d_exp;
            }
            n_sign = !n_sign;
            q = q.wrapping_add(1);
        }
    }
    let out = if rem == 0 {
        ext80_zero(num.sign())
    } else {
        let shift = rem.leading_zeros();
        // 64 位精度保证精确余数不被低精度 PC 截断。
        round_and_pack(
            n_sign,
            exp + 64 - i64::from(shift),
            rem << shift,
            fcw | 0x0300,
            pending,
        )
        .0
    };
    (out, q)
}

/// 精确 80 位 `FPREM`（向零截断）与 `FPREM1`（IEEE 最近偶数）。
fn x87_prem(frame: &mut Frame, ctx: &mut HelperContext, ieee: bool) -> u64 {
    let (num, _, e0) = read_slot(frame, 0);
    let (den, _, e1) = read_slot(frame, 1);
    let mut pending = e0 | e1;
    let (res, q_bits) = match (classify(num), classify(den)) {
        (Class::SNaN, _) | (_, Class::SNaN) | (Class::Infinity, _) | (_, Class::Zero) => {
            pending |= EXC_IE;
            (Ext80::QNAN, None)
        }
        (Class::QNaN, _) => (num, None),
        (_, Class::QNaN) => (den, None),
        (Class::Zero, _) | (_, Class::Infinity) => (num, Some(0u64)),
        (Class::Finite, Class::Finite) => {
            let (out, q) = prem_reduce(num, den, ieee, frame.x87_status as u16, &mut pending);
            (out, Some(q))
        }
    };
    let (mut status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    if let Some(q) = q_bits {
        status &= !(C0_BIT | C1_BIT | C2_BIT | C3_BIT);
        if (q & 4) != 0 {
            status |= C0_BIT;
        }
        if (q & 2) != 0 {
            status |= C3_BIT;
        }
        if (q & 1) != 0 {
            status |= C1_BIT;
        }
    }
    frame.x87_status = status;
    let phys = slot_index(status, 0);
    write_slot(frame, phys, res, res.tag());
    8
}
