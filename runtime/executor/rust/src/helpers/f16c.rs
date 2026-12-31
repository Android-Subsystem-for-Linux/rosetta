//! F16C `VCVTPH2PS`/`VCVTPS2PH` 精确纯 Rust Helper（遵守 IEEE-754 binary16 与 Intel SDM MXCSR/imm8 契约）。
use super::HelperContext;
use crate::state::Frame;

const EXC_IE: u32 = 1 << 0;
const EXC_DE: u32 = 1 << 1;
const EXC_OE: u32 = 1 << 3;
const EXC_UE: u32 = 1 << 4;
const EXC_PE: u32 = 1 << 5;

/// 参数编码：
/// - bits 0..7: `control`（`VCVTPS2PH` 的 `imm8`）
/// - bits 8..12: `destination`（寄存器槽 0..15；内存目的传 16）
/// - bits 13..17: `source`（寄存器槽 0..15，或内存载入的 `q16` = 16）
/// - bit 18: `pack`（`true` = `VCVTPS2PH`，`false` = `VCVTPH2PS`）
/// - bit 19: `wide`（256 位）
/// - bit 20: `memory_dest`（仅 `VCVTPS2PH` 内存目的：结果写入 `ctx.q[16]` 且延迟提交 MXCSR）
pub(crate) const fn encode_args(
    pack: bool,
    wide: bool,
    memory_dest: bool,
    destination: u8,
    source: u8,
    control: u8,
) -> u64 {
    (control as u64)
        | (((destination & 31) as u64) << 8)
        | (((source & 31) as u64) << 13)
        | ((pack as u64) << 18)
        | ((wide as u64) << 19)
        | ((memory_dest as u64) << 20)
}

/// `VCVTPH2PS` 单 lane 转换：忽略 `DAZ`/`FTZ`，仅 SNaN 置 `IE` 并保留符号与 payload。
pub(crate) fn f16_to_f32(half: u16) -> (u32, u32) {
    let sign = u32::from(half >> 15) << 31;
    let exp = u32::from((half >> 10) & 0x1f);
    let frac = u32::from(half & 0x3ff);
    match exp {
        0 => {
            if frac == 0 {
                (sign, 0)
            } else {
                let msb = 31 - frac.leading_zeros();
                let f32_exp = 103 + msb;
                let f32_frac = (frac << (23 - msb)) & 0x007f_ffff;
                (sign | (f32_exp << 23) | f32_frac, 0)
            }
        }
        0x1f => {
            if frac == 0 {
                (sign | 0x7f80_0000, 0)
            } else {
                let flags = if frac & 0x200 == 0 { EXC_IE } else { 0 };
                (sign | 0x7fc0_0000 | (frac << 13), flags)
            }
        }
        _ => (sign | ((exp + 112) << 23) | (frac << 13), 0),
    }
}

/// `VCVTPS2PH` 单 lane 转换：遵守 `imm8[2]`/`MXCSR.RC` 与 `DAZ`，忽略 `FTZ`，采用 x86 舍入后下溢判定。
pub(crate) fn f32_to_f16(bits: u32, mxcsr: u32, control: u8) -> (u16, u32) {
    let rc = if control & 4 != 0 {
        (mxcsr >> 13) & 3
    } else {
        u32::from(control & 3)
    };
    let daz = mxcsr & (1 << 6) != 0;
    let um_unmasked = mxcsr & (1 << 11) == 0;
    let sign = ((bits >> 31) as u16) << 15;
    let neg = sign != 0;
    let exp = (bits >> 23) & 0xff;
    let frac = bits & 0x007f_ffff;

    if exp == 0xff {
        if frac == 0 {
            return (sign | 0x7c00, 0);
        }
        let flags = if frac & 0x0040_0000 == 0 { EXC_IE } else { 0 };
        return (sign | 0x7e00 | ((frac >> 13) as u16), flags);
    }
    if exp == 0 {
        if frac == 0 || daz {
            return (sign, 0);
        }
        let inc = (rc == 1 && neg) || (rc == 2 && !neg);
        return (sign | u16::from(inc), EXC_DE | EXC_UE | EXC_PE);
    }

    let e = exp as i32 - 127;
    let sig = 0x0080_0000 | frac;
    if e >= -15
        && let Some(res) = f32_to_f16_normal(sign, neg, e, sig, rc)
    {
        return res;
    }
    f32_to_f16_subnormal(sign, neg, e, sig, frac, rc, um_unmasked)
}

fn f32_to_f16_normal(sign: u16, neg: bool, e: i32, sig: u32, rc: u32) -> Option<(u16, u32)> {
    let q = sig >> 13;
    let rem = sig & 0x1fff;
    let inexact = rem != 0;
    let inc = match rc {
        0 => rem > 0x1000 || (rem == 0x1000 && (q & 1) != 0),
        1 => neg && inexact,
        2 => !neg && inexact,
        _ => false,
    };
    let mut q_round = q + u32::from(inc);
    let mut biased = (e + 15) as u32;
    if q_round == 0x800 {
        q_round = 0x400;
        biased += 1;
    }
    if biased == 0 {
        return None;
    }
    if biased >= 31 {
        let overflow_inf = rc == 0 || (rc == 1 && neg) || (rc == 2 && !neg);
        let out = if overflow_inf {
            sign | 0x7c00
        } else {
            sign | 0x7bff
        };
        return Some((out, EXC_OE | EXC_PE));
    }
    let flags = if inexact { EXC_PE } else { 0 };
    Some((
        sign | ((biased as u16) << 10) | ((q_round & 0x3ff) as u16),
        flags,
    ))
}

fn f32_to_f16_subnormal(
    sign: u16,
    neg: bool,
    e: i32,
    sig: u32,
    frac: u32,
    rc: u32,
    um_unmasked: bool,
) -> (u16, u32) {
    let shift = (-1 - e) as u32;
    let (q, half_bit, sticky) = if shift >= 25 {
        (0u32, false, true)
    } else if shift == 24 {
        (0u32, true, frac != 0)
    } else {
        let q = sig >> shift;
        let half_bit = (sig >> (shift - 1)) & 1 != 0;
        let sticky = (sig & ((1u32 << (shift - 1)) - 1)) != 0;
        (q, half_bit, sticky)
    };
    let inexact = half_bit || sticky;
    let inc = match rc {
        0 => half_bit && (sticky || (q & 1) != 0),
        1 => neg && inexact,
        2 => !neg && inexact,
        _ => false,
    };
    let q_round = q + u32::from(inc);
    let mut flags = 0u32;
    if inexact {
        flags |= EXC_UE | EXC_PE;
    } else if um_unmasked {
        flags |= EXC_UE;
    }
    (sign | (q_round as u16), flags)
}

/// 返回 0 表示存在未屏蔽 `#XM`（`ctx.scratch[0]` 写异常位，不改架构现场）；返回 8 表示正常完成。
pub(super) extern "C" fn helper_f16c(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[0];
    let control = (packed & 0xff) as u8;
    let destination = ((packed >> 8) & 31) as usize;
    let source = ((packed >> 13) & 31) as usize;
    let pack = (packed >> 18) & 1 != 0;
    let wide = (packed >> 19) & 1 != 0;
    let memory_dest = (packed >> 20) & 1 != 0;
    let mxcsr = frame.mxcsr as u32;
    let unmasked_mask = !((mxcsr >> 7) & 0x3f) & 0x3f;
    let mut flags = 0u32;

    if !pack {
        let src_bytes = ctx.q[source.min(16)];
        let mut low = [0u8; 16];
        let mut high = [0u8; 16];
        let lanes = if wide { 8 } else { 4 };
        for lane in 0..lanes {
            let half = u16::from_le_bytes([src_bytes[lane * 2], src_bytes[lane * 2 + 1]]);
            let (f32_bits, lane_flags) = f16_to_f32(half);
            flags |= lane_flags;
            if lane < 4 {
                low[lane * 4..lane * 4 + 4].copy_from_slice(&f32_bits.to_le_bytes());
            } else {
                high[(lane - 4) * 4..(lane - 4) * 4 + 4].copy_from_slice(&f32_bits.to_le_bytes());
            }
        }
        if flags & unmasked_mask != 0 {
            ctx.scratch[0] = u64::from(flags);
            return 0;
        }
        frame.mxcsr |= u64::from(flags);
        let dst = destination.min(15);
        ctx.q[dst] = low;
        frame.q[16 + dst] = high;
        ctx.scratch[0] = 0;
        return 8;
    }

    let src_low = ctx.q[source.min(15)];
    let src_high = frame.q[16 + source.min(15)];
    let mut out = [0u8; 16];
    let lanes = if wide { 8 } else { 4 };
    for lane in 0..lanes {
        let f32_bits = if lane < 4 {
            u32::from_le_bytes(src_low[lane * 4..lane * 4 + 4].try_into().unwrap())
        } else {
            let base = (lane - 4) * 4;
            u32::from_le_bytes(src_high[base..base + 4].try_into().unwrap())
        };
        let (half, lane_flags) = f32_to_f16(f32_bits, mxcsr, control);
        flags |= lane_flags;
        out[lane * 2..lane * 2 + 2].copy_from_slice(&half.to_le_bytes());
    }
    if flags & unmasked_mask != 0 {
        ctx.scratch[0] = u64::from(flags);
        return 0;
    }
    if memory_dest {
        // 内存目的延后至 store 完成后再提交 MXCSR，防止 store 缺页污染 MXCSR。
        ctx.q[16] = out;
        ctx.scratch[0] = u64::from(flags);
        return 8;
    }
    frame.mxcsr |= u64::from(flags);
    let dst = destination.min(15);
    ctx.q[dst] = out;
    frame.q[16 + dst] = [0; 16];
    ctx.scratch[0] = 0;
    8
}
