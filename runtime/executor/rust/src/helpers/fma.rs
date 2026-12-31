//! FMA3 精确纯 Rust Helper：单次舍入 IEEE-754 FMA、Intel `op1->op2->op3` NaN 优先级与完整 MXCSR/`#XM`。
use super::HelperContext;
use crate::{
    ir::{VectorFmaKind, VectorFmaOrder},
    state::Frame,
};

const EXC_IE: u32 = 1 << 0;
const EXC_DE: u32 = 1 << 1;
const EXC_OE: u32 = 1 << 3;
const EXC_UE: u32 = 1 << 4;
const EXC_PE: u32 = 1 << 5;

#[derive(Clone, Copy)]
pub(crate) struct FmaArgs {
    pub kind: VectorFmaKind,
    pub order: VectorFmaOrder,
    pub destination: u8,
    pub second: u8,
    pub third: u8,
    pub double: bool,
    pub scalar: bool,
    pub wide: bool,
}

/// 参数编码：
/// - bits 0..2: `kind` (0..5)
/// - bits 3..4: `order` (0..2)
/// - bits 5..8: `destination` (0..15)
/// - bits 9..12: `second` (0..15)
/// - bits 13..17: `third` (0..15 为寄存器，16 表示内存载入：`ctx.q[16]` 低 128 位，`ctx.scratch[1..3]` 高 128 位)
/// - bit 18: `double` (`true` = f64, `false` = f32)
/// - bit 19: `scalar`
/// - bit 20: `wide` (256 位)
pub(crate) const fn encode_args(args: FmaArgs) -> u64 {
    let kind_bits = match args.kind {
        VectorFmaKind::Add => 0u64,
        VectorFmaKind::Sub => 1,
        VectorFmaKind::NegAdd => 2,
        VectorFmaKind::NegSub => 3,
        VectorFmaKind::AddSub => 4,
        VectorFmaKind::SubAdd => 5,
    };
    let order_bits = match args.order {
        VectorFmaOrder::FirstThirdSecond => 0u64,
        VectorFmaOrder::SecondFirstThird => 1,
        VectorFmaOrder::SecondThirdFirst => 2,
    };
    kind_bits
        | (order_bits << 3)
        | (((args.destination & 15) as u64) << 5)
        | (((args.second & 15) as u64) << 9)
        | (((args.third & 31) as u64) << 13)
        | ((args.double as u64) << 18)
        | ((args.scalar as u64) << 19)
        | ((args.wide as u64) << 20)
}

#[derive(Clone, Copy)]
struct Format {
    prec: u32,
    exp_bits: u32,
    bias: i32,
    min_exp: i32,
    max_exp: i32,
    exp_mask: u64,
    frac_mask: u64,
    quiet_bit: u64,
    indefinite: u64,
}

const F32_FMT: Format = Format {
    prec: 24,
    exp_bits: 8,
    bias: 127,
    min_exp: -126,
    max_exp: 127,
    exp_mask: 0xff,
    frac_mask: 0x007f_ffff,
    quiet_bit: 0x0040_0000,
    indefinite: 0xffc0_0000,
};

const F64_FMT: Format = Format {
    prec: 53,
    exp_bits: 11,
    bias: 1023,
    min_exp: -1022,
    max_exp: 1023,
    exp_mask: 0x7ff,
    frac_mask: 0x000f_ffff_ffff_ffff,
    quiet_bit: 0x0008_0000_0000_0000,
    indefinite: 0xfff8_0000_0000_0000,
};

#[derive(Clone, Copy)]
struct Unpacked {
    sign: bool,
    exp: i32,
    /// 归一化到 bit 52 为 1（零或特殊值时为 0）。
    man: u64,
    zero: bool,
    inf: bool,
    denormal: bool,
}

impl Format {
    fn sign_shift(self) -> u32 {
        self.prec - 1 + self.exp_bits
    }

    fn is_nan(self, bits: u64) -> bool {
        ((bits >> (self.prec - 1)) & self.exp_mask) == self.exp_mask && (bits & self.frac_mask) != 0
    }

    fn is_snan(self, bits: u64) -> bool {
        self.is_nan(bits) && (bits & self.quiet_bit) == 0
    }

    fn quiet_nan(self, bits: u64) -> u64 {
        bits | self.quiet_bit
    }

    fn pack_zero(self, sign: bool) -> u64 {
        u64::from(sign) << self.sign_shift()
    }

    fn pack_inf(self, sign: bool) -> u64 {
        (u64::from(sign) << self.sign_shift()) | (self.exp_mask << (self.prec - 1))
    }

    fn pack_max_finite(self, sign: bool) -> u64 {
        (u64::from(sign) << self.sign_shift())
            | (((self.max_exp + self.bias) as u64) << (self.prec - 1))
            | self.frac_mask
    }

    fn unpack(self, bits: u64, daz: bool) -> Unpacked {
        let sign = (bits >> self.sign_shift()) & 1 != 0;
        let raw_exp = ((bits >> (self.prec - 1)) & self.exp_mask) as i32;
        let frac = bits & self.frac_mask;
        let scale = 53 - self.prec;
        if raw_exp == self.exp_mask as i32 {
            return Unpacked {
                sign,
                exp: 0,
                man: 0,
                zero: false,
                inf: true,
                denormal: false,
            };
        }
        if raw_exp == 0 {
            if frac == 0 || daz {
                return Unpacked {
                    sign,
                    exp: 0,
                    man: 0,
                    zero: true,
                    inf: false,
                    denormal: false,
                };
            }
            let msb = 63 - frac.leading_zeros();
            let shift = 52 - msb;
            let exp = self.min_exp - ((self.prec - 1 - msb) as i32);
            return Unpacked {
                sign,
                exp,
                man: frac << shift,
                zero: false,
                inf: false,
                denormal: true,
            };
        }
        Unpacked {
            sign,
            exp: raw_exp - self.bias,
            man: ((1u64 << (self.prec - 1)) | frac) << scale,
            zero: false,
            inf: false,
            denormal: false,
        }
    }
}

fn round_inc(rc: u32, sign: bool, q: u64, half_bit: bool, sticky: bool) -> bool {
    let inexact = half_bit || sticky;
    match rc {
        0 => half_bit && (sticky || (q & 1) != 0),
        1 => sign && inexact,
        2 => !sign && inexact,
        _ => false,
    }
}

fn round_normalized(
    fmt: Format,
    sign: bool,
    exp: i32,
    mag: u128,
    tail: bool,
    mxcsr: u32,
) -> (u64, u32) {
    let rc = (mxcsr >> 13) & 3;
    let ftz = mxcsr & (1 << 15) != 0;
    let um_unmasked = mxcsr & (1 << 11) == 0;

    if exp >= fmt.min_exp - 1 {
        let s = 117 - (fmt.prec - 1);
        let q = (mag >> s) as u64;
        let half_bit = ((mag >> (s - 1)) & 1) != 0;
        let sticky = tail || ((mag & ((1u128 << (s - 1)) - 1)) != 0);
        let inexact = half_bit || sticky;
        let mut q_round = q + u64::from(round_inc(rc, sign, q, half_bit, sticky));
        let mut norm_exp = exp;
        if q_round == (1u64 << fmt.prec) {
            q_round >>= 1;
            norm_exp += 1;
        }
        if norm_exp >= fmt.min_exp {
            if norm_exp > fmt.max_exp {
                let overflow_inf = rc == 0 || (rc == 1 && sign) || (rc == 2 && !sign);
                let out = if overflow_inf {
                    fmt.pack_inf(sign)
                } else {
                    fmt.pack_max_finite(sign)
                };
                return (out, EXC_OE | EXC_PE);
            }
            let biased = (norm_exp + fmt.bias) as u64;
            let bits = (u64::from(sign) << fmt.sign_shift())
                | (biased << (fmt.prec - 1))
                | (q_round & fmt.frac_mask);
            return (bits, if inexact { EXC_PE } else { 0 });
        }
    }

    // 舍入后下溢（x86 tininess after rounding）：无界指数按目标精度舍入后仍严格小于 min_exp。
    if ftz && !um_unmasked {
        return (fmt.pack_zero(sign), EXC_UE | EXC_PE);
    }
    let extra = (fmt.min_exp - exp) as u32;
    let s = (117 - (fmt.prec - 1)).saturating_add(extra);
    let (q, half_bit, sticky) = if s >= 119 {
        (0u64, false, true)
    } else if s == 118 {
        (0u64, true, tail || ((mag & ((1u128 << 117) - 1)) != 0))
    } else {
        let q = (mag >> s) as u64;
        let half_bit = ((mag >> (s - 1)) & 1) != 0;
        let sticky = tail || ((mag & ((1u128 << (s - 1)) - 1)) != 0);
        (q, half_bit, sticky)
    };
    let inexact = half_bit || sticky;
    let q_round = q + u64::from(round_inc(rc, sign, q, half_bit, sticky));
    let flags = if inexact {
        EXC_UE | EXC_PE
    } else if um_unmasked {
        EXC_UE
    } else {
        0
    };
    ((u64::from(sign) << fmt.sign_shift()) | q_round, flags)
}

fn fma_lane(
    fmt: Format,
    ops: [u64; 3],
    order: u8,
    neg_prod: bool,
    neg_c: bool,
    mxcsr: u32,
) -> (u64, u32) {
    let [op1, op2, op3] = ops;
    // 1. Intel FMA3 规则：任何 SNaN 均置 IE；若有输入 NaN，按 op1->op2->op3 顺序返回静默后的原符号 NaN，
    // 且 QNaN 遇 0*Inf 不触发 IE（Haswell+）。
    let snan = fmt.is_snan(op1) || fmt.is_snan(op2) || fmt.is_snan(op3);
    for op in [op1, op2, op3] {
        if fmt.is_nan(op) {
            return (fmt.quiet_nan(op), if snan { EXC_IE } else { 0 });
        }
    }
    let (raw_a, raw_b, raw_c) = match order {
        0 => (op1, op3, op2), // 132
        1 => (op2, op1, op3), // 213
        _ => (op2, op3, op1), // 231
    };
    let daz = mxcsr & (1 << 6) != 0;
    let rc = (mxcsr >> 13) & 3;
    let a = fmt.unpack(raw_a, daz);
    let b = fmt.unpack(raw_b, daz);
    let c = fmt.unpack(raw_c, daz);
    let sign_p = a.sign ^ b.sign ^ neg_prod;
    let sign_c = c.sign ^ neg_c;

    // 2. 0*Inf 与 Inf-Inf 属优先级 3 非法操作，压制同 lane 次正规操作数 DE（Intel SDM Vol.1 §4.9.2）。
    if (a.zero && b.inf) || (a.inf && b.zero) {
        return (fmt.indefinite, EXC_IE);
    }
    let flags = if a.denormal || b.denormal || c.denormal {
        EXC_DE
    } else {
        0
    };
    if a.inf || b.inf {
        if c.inf && sign_p != sign_c {
            return (fmt.indefinite, EXC_IE);
        }
        return (fmt.pack_inf(sign_p), flags);
    }
    if c.inf {
        return (fmt.pack_inf(sign_c), flags);
    }

    // 3. 零输入快速路径与常规有限值精确乘加。
    if a.zero || b.zero {
        if c.zero {
            let sign = if sign_p == sign_c { sign_p } else { rc == 1 };
            return (fmt.pack_zero(sign), flags);
        }
        let mag = u128::from(c.man) << 65;
        let (bits, round_flags) = round_normalized(fmt, sign_c, c.exp, mag, false, mxcsr);
        return (bits, flags | round_flags);
    }
    let (bits, round_flags) = fma_finite(fmt, a, b, c, sign_p, sign_c, mxcsr);
    (bits, flags | round_flags)
}

fn fma_finite(
    fmt: Format,
    a: Unpacked,
    b: Unpacked,
    c: Unpacked,
    sign_p: bool,
    sign_c: bool,
    mxcsr: u32,
) -> (u64, u32) {
    let rc = (mxcsr >> 13) & 3;
    // 精确积 (sig_p: bit 105 为 1) 与精确加数 (sig_c: bit 105 为 1)。
    let prod = u128::from(a.man) * u128::from(b.man);
    let (sig_p, exp_p) = if prod < (1u128 << 105) {
        (prod << 1, a.exp + b.exp)
    } else {
        (prod, a.exp + b.exp + 1)
    };
    if c.zero {
        return round_normalized(fmt, sign_p, exp_p, sig_p << 12, false, mxcsr);
    }
    let sig_c = u128::from(c.man) << 53;
    let ((hi_s, hi_e, hi_m), (lo_s, lo_e, lo_m)) =
        if exp_p > c.exp || (exp_p == c.exp && sig_p >= sig_c) {
            ((sign_p, exp_p, sig_p), (sign_c, c.exp, sig_c))
        } else {
            ((sign_c, c.exp, sig_c), (sign_p, exp_p, sig_p))
        };

    let diff = (hi_e - lo_e) as u32;
    let h = hi_m << 12; // MSB at bit 117, bits 0..11 == 0
    let (shifted, tail) = if diff == 0 {
        (lo_m << 12, false)
    } else if diff >= 120 {
        (0u128, true)
    } else {
        let lo_ext = lo_m << 12;
        let shifted = lo_ext >> diff;
        let dropped = (lo_ext & ((1u128 << diff) - 1)) != 0;
        (shifted, dropped)
    };

    let (mut mag, mut exp, mut out_tail) = if hi_s == lo_s {
        (h + shifted, hi_e, tail)
    } else {
        let sub = h - shifted - u128::from(tail);
        if sub == 0 && !tail {
            return (fmt.pack_zero(rc == 1), 0);
        }
        (sub, hi_e, tail)
    };

    if mag >= (1u128 << 118) {
        out_tail |= (mag & 1) != 0;
        mag >>= 1;
        exp += 1;
    } else {
        let msb = 127 - mag.leading_zeros();
        if msb < 117 {
            let shift = 117 - msb;
            mag <<= shift;
            exp -= shift as i32;
        }
    }
    round_normalized(fmt, hi_s, exp, mag, out_tail, mxcsr)
}

#[cfg(test)]
pub(crate) fn fma_f32(
    ops: [u32; 3],
    order: VectorFmaOrder,
    neg_prod: bool,
    neg_c: bool,
    mxcsr: u32,
) -> (u32, u32) {
    let order_code = match order {
        VectorFmaOrder::FirstThirdSecond => 0,
        VectorFmaOrder::SecondFirstThird => 1,
        VectorFmaOrder::SecondThirdFirst => 2,
    };
    let (bits, flags) = fma_lane(
        F32_FMT,
        ops.map(u64::from),
        order_code,
        neg_prod,
        neg_c,
        mxcsr,
    );
    (bits as u32, flags)
}

#[cfg(test)]
pub(crate) fn fma_f64(
    ops: [u64; 3],
    order: VectorFmaOrder,
    neg_prod: bool,
    neg_c: bool,
    mxcsr: u32,
) -> (u64, u32) {
    let order_code = match order {
        VectorFmaOrder::FirstThirdSecond => 0,
        VectorFmaOrder::SecondFirstThird => 1,
        VectorFmaOrder::SecondThirdFirst => 2,
    };
    fma_lane(F64_FMT, ops, order_code, neg_prod, neg_c, mxcsr)
}

fn lane_signs(kind: u8, lane: usize) -> (bool, bool) {
    match kind {
        0 => (false, false),         // VFMADD
        1 => (false, true),          // VFMSUB
        2 => (true, false),          // VFNMADD
        3 => (true, true),           // VFNMSUB
        4 => (false, lane & 1 == 0), // VFMADDSUB: even -, odd +
        _ => (false, lane & 1 != 0), // VFMSUBADD: even +, odd -
    }
}

fn read_lane(low: &[u8; 16], high: &[u8; 16], lane: usize, double: bool) -> u64 {
    if double {
        let half = if lane < 2 { low } else { high };
        let base = (lane & 1) * 8;
        u64::from_le_bytes(half[base..base + 8].try_into().unwrap())
    } else {
        let half = if lane < 4 { low } else { high };
        let base = (lane & 3) * 4;
        u64::from(u32::from_le_bytes(half[base..base + 4].try_into().unwrap()))
    }
}

fn write_lane(low: &mut [u8; 16], high: &mut [u8; 16], lane: usize, double: bool, val: u64) {
    if double {
        let half = if lane < 2 { low } else { high };
        let base = (lane & 1) * 8;
        half[base..base + 8].copy_from_slice(&val.to_le_bytes());
    } else {
        let half = if lane < 4 { low } else { high };
        let base = (lane & 3) * 4;
        half[base..base + 4].copy_from_slice(&(val as u32).to_le_bytes());
    }
}

/// 返回 0 表示存在未屏蔽 `#XM`（`ctx.scratch[0]` 写异常位，不改架构现场）；返回 8 表示已提交完成。
pub(super) extern "C" fn helper_fma(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[0];
    let kind = (packed & 7) as u8;
    let order = ((packed >> 3) & 3) as u8;
    let dst = ((packed >> 5) & 15) as usize;
    let second = ((packed >> 9) & 15) as usize;
    let third = ((packed >> 13) & 31) as usize;
    let double = (packed >> 18) & 1 != 0;
    let scalar = (packed >> 19) & 1 != 0;
    let wide = (packed >> 20) & 1 != 0;

    let op1_lo = ctx.q[dst];
    let op1_hi = frame.q[16 + dst];
    let op2_lo = ctx.q[second];
    let op2_hi = frame.q[16 + second];
    let (op3_lo, op3_hi) = if third >= 16 {
        let mut hi = [0u8; 16];
        hi[..8].copy_from_slice(&ctx.scratch[1].to_le_bytes());
        hi[8..].copy_from_slice(&ctx.scratch[2].to_le_bytes());
        (ctx.q[16], hi)
    } else {
        (ctx.q[third], frame.q[16 + third])
    };

    let fmt = if double { F64_FMT } else { F32_FMT };
    let mxcsr = frame.mxcsr as u32;
    let lanes = if scalar {
        1
    } else if wide {
        if double { 4 } else { 8 }
    } else if double {
        2
    } else {
        4
    };
    let mut out_lo = if scalar { op1_lo } else { [0u8; 16] };
    let mut out_hi = [0u8; 16];
    let mut flags = 0u32;
    for lane in 0..lanes {
        let a = read_lane(&op1_lo, &op1_hi, lane, double);
        let b = read_lane(&op2_lo, &op2_hi, lane, double);
        let c = read_lane(&op3_lo, &op3_hi, lane, double);
        let (neg_prod, neg_c) = lane_signs(kind, lane);
        let (res, lane_flags) = fma_lane(fmt, [a, b, c], order, neg_prod, neg_c, mxcsr);
        flags |= lane_flags;
        write_lane(&mut out_lo, &mut out_hi, lane, double, res);
    }

    let unmasked_mask = !((mxcsr >> 7) & 0x3f) & 0x3f;
    if flags & unmasked_mask != 0 {
        ctx.scratch[0] = u64::from(flags);
        return 0;
    }
    frame.mxcsr |= u64::from(flags);
    ctx.q[dst] = out_lo;
    frame.q[16 + dst] = out_hi;
    ctx.scratch[0] = 0;
    8
}
