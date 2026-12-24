//! 32 位与传统 x86 冷路径 Helper：`SAHF`/`LAHF` 与 BCD（`DAA`/`DAS`/`AAA`/`AAS`/`AAM`/`AAD`/`SALC`）。
use super::HelperContext;
use crate::state::Frame;

const FLAG_CF: u64 = 1 << 0;
const FLAG_PF: u64 = 1 << 2;
const FLAG_AF: u64 = 1 << 4;
const FLAG_ZF: u64 = 1 << 6;
const FLAG_SF: u64 = 1 << 7;
const SAHF_MASK: u64 = FLAG_CF | FLAG_PF | FLAG_AF | FLAG_ZF | FLAG_SF;

fn materialize(frame: &mut Frame, ctx: &mut HelperContext) {
    frame.deferred = ctx.deferred;
    let ok = frame.materialize_flags();
    debug_assert!(ok.is_ok());
    frame.deferred = [0; 4];
    ctx.deferred = [0; 4];
}

fn szp_flags(byte: u8) -> u64 {
    let pf = u64::from(byte.count_ones().is_multiple_of(2)) << 2;
    let zf = u64::from(byte == 0) << 6;
    let sf = u64::from((byte & 0x80) != 0) << 7;
    pf | zf | sf
}

/// `scratch[0]`: 0 = SAHF, 1 = LAHF, 2 = 仅物化延迟标志（供 PUSHF 冷路径使用）。
pub(super) extern "C" fn helper_x86_flags(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    materialize(frame, ctx);
    match ctx.scratch[0] {
        0 => {
            let ah = (ctx.gpr[0] >> 8) & SAHF_MASK;
            frame.flags = (frame.flags & !SAHF_MASK) | ah;
        }
        1 => {
            let ah = (frame.flags & SAHF_MASK) | 2;
            ctx.gpr[0] = (ctx.gpr[0] & !0xff00) | (ah << 8);
        }
        _ => {}
    }
    0
}

fn bcd_adjust_byte(al: u8, old_cf: bool, old_af: bool, sub: bool) -> (u8, u64) {
    let mut out = al;
    let mut cf = false;
    let af = if (al & 0x0f) > 9 || old_af {
        let (next, carry) = if sub {
            out.overflowing_sub(6)
        } else {
            out.overflowing_add(6)
        };
        out = next;
        cf = old_cf || carry;
        true
    } else {
        false
    };
    if al > 0x99 || old_cf {
        out = if sub {
            out.wrapping_sub(0x60)
        } else {
            out.wrapping_add(0x60)
        };
        cf = true;
    }
    (out, szp_flags(out) | u64::from(cf) | (u64::from(af) << 4))
}

fn ascii_adjust_ax(al: u8, ah: u8, old_af: bool, sub: bool) -> (u8, u8, u64) {
    let adjust = (al & 0x0f) > 9 || old_af;
    let (new_al, new_ah) = if adjust {
        let ax = (u16::from(ah) << 8) | u16::from(al);
        let next = if sub {
            ax.wrapping_sub(6)
        } else {
            ax.wrapping_add(0x0106)
        };
        let high = (next >> 8) as u8;
        (
            (next & 0x0f) as u8,
            if sub { high.wrapping_sub(1) } else { high },
        )
    } else {
        (al & 0x0f, ah)
    };
    let cf_af = if adjust { FLAG_CF | FLAG_AF } else { 0 };
    (new_al, new_ah, cf_af)
}

/// `scratch[0]` 低 8 位操作码：0=DAA, 1=DAS, 2=AAA, 3=AAS, 4=AAM(base=bits 8..16), 5=AAD(base), 6=SALC。
pub(super) extern "C" fn helper_x86_bcd(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    materialize(frame, ctx);
    let op = ctx.scratch[0] & 0xff;
    let base = ((ctx.scratch[0] >> 8) & 0xff) as u8;
    let old_cf = (frame.flags & FLAG_CF) != 0;
    let old_af = (frame.flags & FLAG_AF) != 0;
    let al = (ctx.gpr[0] & 0xff) as u8;
    let ah = ((ctx.gpr[0] >> 8) & 0xff) as u8;

    match op {
        0 | 1 => {
            let (out, flags) = bcd_adjust_byte(al, old_cf, old_af, op == 1);
            ctx.gpr[0] = (ctx.gpr[0] & !0xff) | u64::from(out);
            frame.flags = (frame.flags & !SAHF_MASK) | flags;
        }
        2 | 3 => {
            let (new_al, new_ah, cf_af) = ascii_adjust_ax(al, ah, old_af, op == 3);
            ctx.gpr[0] = (ctx.gpr[0] & !0xffff) | (u64::from(new_ah) << 8) | u64::from(new_al);
            frame.flags = (frame.flags & !(FLAG_CF | FLAG_AF)) | cf_af;
        }
        4 => {
            let (q, r) = (al / base, al % base);
            ctx.gpr[0] = (ctx.gpr[0] & !0xffff) | (u64::from(q) << 8) | u64::from(r);
            frame.flags = (frame.flags & !SAHF_MASK) | szp_flags(r);
        }
        5 => {
            let out = al.wrapping_add(ah.wrapping_mul(base));
            ctx.gpr[0] = (ctx.gpr[0] & !0xffff) | u64::from(out);
            frame.flags = (frame.flags & !SAHF_MASK) | szp_flags(out);
        }
        _ => {
            ctx.gpr[0] = (ctx.gpr[0] & !0xff) | if old_cf { 0xff } else { 0 };
        }
    }
    0
}
