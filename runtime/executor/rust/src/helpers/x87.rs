//! x87 80 位寄存器栈、异常状态机与 Helper 入口；零 guest 访存、零分配。
use super::{HelperContext, x87_arith, x87_convert};
use crate::{
    ir::{Width, X87Binary, X87Constant, X87Width},
    state::Frame,
};

pub(super) const EXC_IE: u32 = 1 << 0;
pub(super) const EXC_DE: u32 = 1 << 1;
pub(super) const EXC_ZE: u32 = 1 << 2;
pub(super) const EXC_OE: u32 = 1 << 3;
pub(super) const EXC_UE: u32 = 1 << 4;
pub(super) const EXC_PE: u32 = 1 << 5;
pub(super) const STACK_OVERFLOW: u32 = EXC_IE | (1 << 8);
pub(super) const STACK_UNDERFLOW: u32 = EXC_IE | (2 << 8);

pub(super) const TAG_VALID: u64 = 0;
pub(super) const TAG_ZERO: u64 = 1;
pub(super) const TAG_SPECIAL: u64 = 2;
pub(super) const TAG_EMPTY: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ext80 {
    pub sig: u64,
    pub exp: u16,
}

impl Ext80 {
    pub(crate) const QNAN: Self = Self {
        sig: 0xc000_0000_0000_0000,
        exp: 0xffff,
    };

    pub(crate) const fn tag(self) -> u64 {
        match self.exp & 0x7fff {
            0 if self.sig == 0 => TAG_ZERO,
            0 | 0x7fff => TAG_SPECIAL,
            _ => TAG_VALID,
        }
    }

    pub(super) const fn sign(self) -> bool {
        (self.exp >> 15) != 0
    }

    pub(super) const fn biased_exp(self) -> u16 {
        self.exp & 0x7fff
    }
}

pub(crate) fn encode_load_stack(index: u8) -> u64 {
    u64::from(index & 7)
}

pub(crate) fn encode_load_constant(constant: X87Constant) -> u64 {
    8 + match constant {
        X87Constant::One => 0,
        X87Constant::Log2Ten => 1,
        X87Constant::Log2E => 2,
        X87Constant::Pi => 3,
        X87Constant::Log10Two => 4,
        X87Constant::NaturalLogTwo => 5,
        X87Constant::Zero => 6,
    }
}

pub(crate) fn encode_load_memory(width: X87Width) -> u64 {
    match width {
        X87Width::Single => 16,
        X87Width::Double => 17,
        X87Width::Extended => 18,
    }
}

pub(crate) fn encode_load_integer(width: Width) -> u64 {
    match width {
        Width::Half => 20,
        Width::Word => 21,
        _ => 22,
    }
}

pub(crate) fn encode_store_stack(index: u8, pop: bool) -> u64 {
    u64::from(index & 7) | (u64::from(pop) << 4)
}

pub(crate) fn encode_store_memory(width: X87Width, pop: bool) -> u64 {
    let code = match width {
        X87Width::Single => 8,
        X87Width::Double => 9,
        X87Width::Extended => 10,
    };
    code | (u64::from(pop) << 4)
}

pub(crate) fn encode_store_integer(width: Width, truncate: bool, pop: bool) -> u64 {
    let code = match width {
        Width::Half => 0,
        Width::Word => 1,
        _ => 2,
    };
    code | (u64::from(truncate) << 2) | (u64::from(pop) << 3)
}

pub(crate) fn encode_compare(source_code: u64, ordered: bool, rflags: bool, pop: u8) -> u64 {
    (source_code & 31)
        | (u64::from(ordered) << 5)
        | (u64::from(rflags) << 6)
        | (u64::from(pop & 3) << 7)
}

pub(crate) fn encode_binary(kind: X87Binary, destination: u8, source_code: u64, pop: bool) -> u64 {
    let op = match kind {
        X87Binary::Add => 0,
        X87Binary::Subtract => 1,
        X87Binary::ReverseSubtract => 2,
        X87Binary::Multiply => 3,
        X87Binary::Divide => 4,
        X87Binary::ReverseDivide => 5,
    };
    op | (u64::from(destination & 7) << 3) | (u64::from(pop) << 6) | (source_code << 8)
}

pub(super) fn slot_index(status: u64, logical: usize) -> usize {
    (((status >> 27) as usize) + logical) & 7
}

pub(super) fn get_tag(status: u64, phys: usize) -> u64 {
    (status >> (32 + phys * 2)) & 3
}

pub(super) fn set_tag(status: u64, phys: usize, tag: u64) -> u64 {
    let shift = 32 + phys * 2;
    (status & !(3u64 << shift)) | ((tag & 3) << shift)
}

pub(super) fn set_top(status: u64, top: usize) -> u64 {
    (status & !0x3800_0000) | (((top & 7) as u64) << 27)
}

pub(super) fn pop_status(status: u64) -> u64 {
    let top = ((status >> 27) & 7) as usize;
    let status = set_tag(status, top, TAG_EMPTY);
    set_top(status, (top + 1) & 7)
}

pub(super) fn read_slot(frame: &Frame, logical: usize) -> (Ext80, u64, u32) {
    let phys = slot_index(frame.x87_status, logical);
    let tag = get_tag(frame.x87_status, phys);
    if tag == TAG_EMPTY {
        return (Ext80::QNAN, TAG_SPECIAL, STACK_UNDERFLOW);
    }
    let raw = &frame.x87[phys];
    let sig = u64::from_le_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]);
    let exp = u16::from_le_bytes([raw[8], raw[9]]);
    (Ext80 { sig, exp }, tag, 0)
}

pub(super) fn write_slot(frame: &mut Frame, phys: usize, value: Ext80, tag: u64) {
    frame.x87_status = set_tag(frame.x87_status, phys, tag);
    let slot = &mut frame.x87[phys];
    *slot = [0; 16];
    slot[..8].copy_from_slice(&value.sig.to_le_bytes());
    slot[8..10].copy_from_slice(&value.exp.to_le_bytes());
}

/// 将挂起异常与栈故障位合并到 `status`，返回 `(new_status, unmasked_fault)`。
pub(super) fn apply_exceptions(mut status: u64, pending: u32) -> (u64, bool) {
    if pending == 0 {
        return (status, false);
    }
    let flags = pending & 0x3f;
    status |= u64::from(flags) << 16;
    let stack = (pending >> 8) & 3;
    if stack != 0 {
        status |= 1 << 22;
        if stack == 1 {
            status |= 1 << 25;
        } else {
            status &= !(1 << 25);
        }
    }
    let unmasked = flags & !((status as u32) & 0x3f);
    (status, unmasked != 0)
}

pub(super) fn set_c1(status: u64, rounded_up: bool) -> u64 {
    if rounded_up {
        status | (1 << 25)
    } else {
        status & !(1 << 25)
    }
}

const X87_CONSTANTS: [(u64, u16, u64); 7] = [
    (0x8000_0000_0000_0000, 0x3fff, TAG_VALID),
    (0xd49a_784b_cd1b_8afe, 0x4000, TAG_VALID),
    (0xb8aa_3b29_5c17_f0bc, 0x3fff, TAG_VALID),
    (0xc90f_daa2_2168_c235, 0x4000, TAG_VALID),
    (0x9a20_9a84_fbcf_f798, 0x3ffd, TAG_VALID),
    (0xb172_17f7_d1cf_79ac, 0x3ffe, TAG_VALID),
    (0, 0, TAG_ZERO),
];

fn constant_value(code: u64) -> (Ext80, u64) {
    let (sig, exp, tag) = X87_CONSTANTS[usize::try_from(code).unwrap_or(6).min(6)];
    (Ext80 { sig, exp }, tag)
}

fn decode_source(frame: &Frame, code: u64, raw_low: u64, raw_high: u64) -> (Ext80, u64, u32) {
    match code {
        0..=7 => read_slot(frame, code as usize),
        8..=14 => {
            let (val, tag) = constant_value(code - 8);
            (val, tag, 0)
        }
        16 => {
            let (val, exc) = x87_convert::from_f32_bits(raw_low as u32);
            (val, val.tag(), exc)
        }
        17 => {
            let (val, exc) = x87_convert::from_f64_bits(raw_low);
            (val, val.tag(), exc)
        }
        18 => {
            let (val, exc) = x87_convert::from_ext80_raw(raw_low, raw_high as u16);
            (val, val.tag(), exc)
        }
        20 => {
            let val = x87_convert::from_i64(i64::from(raw_low as u16 as i16));
            (val, val.tag(), 0)
        }
        21 => {
            let val = x87_convert::from_i64(i64::from(raw_low as u32 as i32));
            (val, val.tag(), 0)
        }
        _ => {
            let val = x87_convert::from_i64(raw_low as i64);
            (val, val.tag(), 0)
        }
    }
}

pub(super) extern "C" fn helper_x87_load(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (mut val, mut tag, mut pending) =
        decode_source(frame, ctx.scratch[2], ctx.scratch[0], ctx.scratch[1]);
    let next_top = (((frame.x87_status >> 27) as usize) + 7) & 7;
    if (pending >> 8) & 3 == 0 && get_tag(frame.x87_status, next_top) != TAG_EMPTY {
        pending = (pending & 0x3f) | STACK_OVERFLOW;
        val = Ext80::QNAN;
        tag = TAG_SPECIAL;
    }
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    frame.x87_status = set_top(status, next_top);
    write_slot(frame, next_top, val, tag);
    8
}

pub(super) extern "C" fn helper_x87_store(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[0];
    let target = packed & 15;
    let pop = (packed >> 4) & 1 != 0;
    let (val, tag, mut pending) = read_slot(frame, 0);
    if target < 8 {
        let (status, fault) = apply_exceptions(frame.x87_status, pending);
        if fault {
            ctx.scratch[0] = status;
            return 0;
        }
        frame.x87_status = status;
        let phys = slot_index(frame.x87_status, target as usize);
        write_slot(frame, phys, val, tag);
        if pop {
            frame.x87_status = pop_status(frame.x87_status);
        }
        return 8;
    }
    // 内存存储：此处绝不修改 Frame，待 JIT 在 Arena 写回 guest 内存后再提交最终 X87_STATUS。
    let (lo, hi) = match target {
        8 => {
            let (raw, exc) = x87_convert::to_narrow(val, true, (frame.x87_status >> 10) & 3);
            pending |= exc;
            (raw, 0)
        }
        9 => {
            let (raw, exc) = x87_convert::to_narrow(val, false, (frame.x87_status >> 10) & 3);
            pending |= exc;
            (raw, 0)
        }
        _ => (val.sig, u64::from(val.exp)),
    };
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    ctx.scratch[0] = lo;
    ctx.scratch[1] = hi;
    ctx.scratch[2] = if pop { pop_status(status) } else { status };
    8
}

pub(super) extern "C" fn helper_x87_store_integer(
    frame: &mut Frame,
    ctx: &mut HelperContext,
) -> u64 {
    let packed = ctx.scratch[0];
    let bits = match packed & 3 {
        0 => 16u32,
        1 => 32u32,
        _ => 64u32,
    };
    let truncate = (packed >> 2) & 1 != 0;
    let pop = (packed >> 3) & 1 != 0;
    let (val, _, stack_exc) = read_slot(frame, 0);
    let rc = if truncate {
        3
    } else {
        (frame.x87_status >> 10) & 3
    };
    let (raw, conv_exc) = x87_convert::to_integer(val, bits, rc);
    let pending = if conv_exc & EXC_IE != 0 {
        (stack_exc & !EXC_PE) | conv_exc
    } else {
        stack_exc | conv_exc
    };
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    ctx.scratch[0] = raw;
    ctx.scratch[2] = if pop { pop_status(status) } else { status };
    8
}

pub(super) extern "C" fn helper_x87_sign(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let absolute = ctx.scratch[0] != 0;
    let (mut val, tag, pending) = read_slot(frame, 0);
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    if absolute {
        val.exp &= 0x7fff;
    } else {
        val.exp ^= 0x8000;
    }
    frame.x87_status = status;
    let phys = slot_index(frame.x87_status, 0);
    write_slot(frame, phys, val, tag);
    8
}

pub(super) extern "C" fn helper_x87_exchange(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let other = (ctx.scratch[0] & 7) as usize;
    let (v0, t0, e0) = read_slot(frame, 0);
    let (v1, t1, e1) = read_slot(frame, other);
    let (status, fault) = apply_exceptions(frame.x87_status, e0 | e1);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    frame.x87_status = status;
    let p0 = slot_index(frame.x87_status, 0);
    let p1 = slot_index(frame.x87_status, other);
    write_slot(frame, p0, v1, t1);
    write_slot(frame, p1, v0, t0);
    8
}

fn compare_nan_kind(v: Ext80) -> u8 {
    if v.biased_exp() != 0x7fff || (v.sig & 0x7fff_ffff_ffff_ffff) == 0 {
        0
    } else if v.sig & (1u64 << 62) != 0 {
        1
    } else {
        3
    }
}

fn compare_values(left: Ext80, right: Ext80, ordered: bool, pending: &mut u32) -> u8 {
    let nan = compare_nan_kind(left) | compare_nan_kind(right);
    if nan & 1 != 0 {
        if ordered || (nan & 2 != 0) {
            *pending |= EXC_IE;
        }
        return 3;
    }
    let lz = left.biased_exp() == 0 && left.sig == 0;
    let rz = right.biased_exp() == 0 && right.sig == 0;
    if lz && rz {
        return 2;
    }
    if left.sign() != right.sign() {
        return u8::from(left.sign());
    }
    let lm = (left.biased_exp(), left.sig);
    let rm = (right.biased_exp(), right.sig);
    if lm == rm {
        2
    } else if (lm > rm) == !left.sign() {
        0
    } else {
        1
    }
}

pub(super) extern "C" fn helper_x87_compare(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[2];
    let source_code = packed & 31;
    let ordered = (packed >> 5) & 1 != 0;
    let rflags = (packed >> 6) & 1 != 0;
    let pops = ((packed >> 7) & 3) as usize;
    let (left, _, e0) = read_slot(frame, 0);
    let (right, _, e1) = decode_source(frame, source_code, ctx.scratch[0], ctx.scratch[1]);
    let mut pending = e0 | e1;
    let cond = compare_values(left, right, ordered, &mut pending);
    let (mut status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    if rflags {
        // 先物化前序指令留在 x19..x22 的延迟标志，避免覆盖 SF/OF/AF。
        frame.deferred = ctx.deferred;
        let materialized = frame.materialize_flags();
        debug_assert!(materialized.is_ok());
        let bits = match cond {
            0 => 0u64,
            1 => 1,
            2 => 0x40,
            _ => 0x45,
        };
        frame.flags = (frame.flags & !0x45) | bits;
        frame.deferred = [0; 4];
        ctx.deferred = [0; 4];
    } else {
        let bits = match cond {
            0 => 0u64,
            1 => 1 << 24,
            2 => 1 << 30,
            _ => 0x4500_0000,
        };
        status = (status & !0x4700_0000) | bits;
    }
    for _ in 0..pops {
        status = pop_status(status);
    }
    frame.x87_status = status;
    8
}

fn x87_fxam(frame: &mut Frame) {
    let phys = slot_index(frame.x87_status, 0);
    let tag = get_tag(frame.x87_status, phys);
    let raw = &frame.x87[phys];
    let sig = u64::from_le_bytes(raw[0..8].try_into().unwrap());
    let exp = u16::from_le_bytes([raw[8], raw[9]]);
    let sign = (exp >> 15) != 0;
    let biased = exp & 0x7fff;
    let (c3, c2, c0) = match (tag == TAG_EMPTY, biased, sig >> 63, sig & ((1 << 63) - 1)) {
        (true, _, _, _) => (true, false, true),
        (false, 0, 0, 0) => (true, false, false),
        (false, 0, _, _) => (true, true, false),
        (false, 0x7fff, 1, 0) => (false, true, true),
        (false, 0x7fff, 1, _) => (false, false, true),
        (false, _, 0, _) => (false, false, false),
        (false, _, _, _) => (false, true, false),
    };
    let bits = (u64::from(c0) << 24)
        | (u64::from(sign) << 25)
        | (u64::from(c2) << 26)
        | (u64::from(c3) << 30);
    frame.x87_status = (frame.x87_status & !0x4700_0000) | bits;
}

/// 杂项 x87 栈操作：`scratch[0]` 低 8 位：0=FXAM, 1=FCMOV(src=bits 8..11), 2=FFREE(idx=8..11, pop=11), 3=StepTop(inc=8)。
pub(super) extern "C" fn helper_x87_misc(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[0];
    match packed & 0xff {
        0 => {
            x87_fxam(frame);
            8
        }
        1 => {
            let src = ((packed >> 8) & 7) as usize;
            let (val, tag, pending) = read_slot(frame, src);
            let (status, fault) = apply_exceptions(frame.x87_status, pending);
            if fault {
                ctx.scratch[0] = status;
                return 0;
            }
            frame.x87_status = status;
            write_slot(frame, slot_index(status, 0), val, tag);
            8
        }
        2 => {
            let idx = ((packed >> 8) & 7) as usize;
            let pop = ((packed >> 11) & 1) != 0;
            let mut status = set_tag(
                frame.x87_status,
                slot_index(frame.x87_status, idx),
                TAG_EMPTY,
            );
            if pop {
                let top = ((status >> 27) & 7) as usize;
                status = set_top(status, (top + 1) & 7);
            }
            frame.x87_status = status;
            8
        }
        _ => {
            let inc = ((packed >> 8) & 1) != 0;
            let top = ((frame.x87_status >> 27) & 7) as usize;
            let next = if inc { (top + 1) & 7 } else { (top + 7) & 7 };
            frame.x87_status = set_top(frame.x87_status & !(1 << 25), next);
            8
        }
    }
}

pub(super) extern "C" fn helper_x87_binary(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[2];
    let op = (packed & 7) as u8;
    let destination = ((packed >> 3) & 7) as usize;
    let pop = (packed >> 6) & 1 != 0;
    let source_code = (packed >> 8) & 31;
    let (mut left, _, e0) = read_slot(frame, destination);
    let (mut right, _, e1) = decode_source(frame, source_code, ctx.scratch[0], ctx.scratch[1]);
    let mut pending = e0 | e1;
    if matches!(op, 2 | 5) {
        core::mem::swap(&mut left, &mut right);
    }
    let (val, c1) = x87_arith::binary(op, left, right, frame.x87_status as u16, &mut pending);
    commit_arithmetic(frame, ctx, destination, pop, val, c1, pending)
}

pub(super) extern "C" fn helper_x87_sqrt(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    let (val, c1) = x87_arith::sqrt(src, frame.x87_status as u16, &mut pending);
    commit_arithmetic(frame, ctx, 0, false, val, c1, pending)
}

pub(super) extern "C" fn helper_x87_round_integral(
    frame: &mut Frame,
    ctx: &mut HelperContext,
) -> u64 {
    let (src, _, mut pending) = read_slot(frame, 0);
    let (val, c1) = x87_convert::round_integral(src, frame.x87_status as u16, &mut pending);
    commit_arithmetic(frame, ctx, 0, false, val, c1, pending)
}

fn commit_arithmetic(
    frame: &mut Frame,
    ctx: &mut HelperContext,
    destination: usize,
    pop: bool,
    val: Ext80,
    c1: bool,
    pending: u32,
) -> u64 {
    let (status, fault) = apply_exceptions(frame.x87_status, pending);
    if fault {
        ctx.scratch[0] = status;
        return 0;
    }
    frame.x87_status = set_c1(status, c1);
    let phys = slot_index(frame.x87_status, destination);
    write_slot(frame, phys, val, val.tag());
    if pop {
        frame.x87_status = pop_status(frame.x87_status);
    }
    8
}
