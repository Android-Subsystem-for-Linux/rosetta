//! SSE4.2 PCMP{E,I}STR{I,M} 字符串矩阵、极性、标志与结果提交纯 Rust Helper。
use super::HelperContext;
use crate::{ir::StringCompareResult, state::Frame};

pub(crate) fn encode_args(
    implicit: bool,
    result: StringCompareResult,
    left: u8,
    right: u8,
    control: u8,
    vex: bool,
) -> u64 {
    u64::from(control)
        | (u64::from(left & 15) << 8)
        | (u64::from(right.min(16)) << 12)
        | (u64::from(implicit) << 17)
        | (u64::from(result == StringCompareResult::Mask) << 18)
        | (u64::from(vex) << 19)
}

fn lane_signed(bytes: &[u8; 16], index: usize, word: bool, signed: bool) -> i32 {
    if word {
        let raw = u16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]);
        if signed {
            i32::from(raw as i16)
        } else {
            i32::from(raw)
        }
    } else {
        let raw = bytes[index];
        if signed {
            i32::from(raw as i8)
        } else {
            i32::from(raw)
        }
    }
}

fn implicit_length(bytes: &[u8; 16], word: bool) -> usize {
    let count = if word { 8 } else { 16 };
    for index in 0..count {
        if lane_signed(bytes, index, word, false) == 0 {
            return index;
        }
    }
    count
}

fn explicit_length(raw: u64, word: bool) -> usize {
    let count = if word { 8u32 } else { 16u32 };
    (raw as u32 as i32).unsigned_abs().min(count) as usize
}

#[derive(Clone, Copy)]
struct Matrix<'a> {
    left: &'a [u8; 16],
    right: &'a [u8; 16],
    len_left: usize,
    len_right: usize,
    control: u8,
}

impl Matrix<'_> {
    fn cell(self, i: usize, j: usize) -> bool {
        let mode = (self.control >> 2) & 3;
        match (i < self.len_left, j < self.len_right) {
            (true, true) => {
                let word = self.control & 1 != 0;
                let signed = self.control & 2 != 0;
                let a = lane_signed(self.left, i, word, signed);
                let b = lane_signed(self.right, j, word, signed);
                if mode == 1 {
                    if i & 1 == 0 { a <= b } else { a >= b }
                } else {
                    a == b
                }
            }
            (true, false) => false,
            (false, true) => mode == 3,
            (false, false) => mode >= 2,
        }
    }

    fn aggregate(self, count: usize) -> u32 {
        match (self.control >> 2) & 3 {
            0 => (0..count).fold(0u32, |mask, j| {
                let hit = (0..count).any(|i| self.cell(i, j));
                mask | (u32::from(hit) << j)
            }),
            1 => (0..count).fold(0u32, |mask, j| {
                let hit = (0..count)
                    .step_by(2)
                    .any(|i| self.cell(i, j) && self.cell(i + 1, j));
                mask | (u32::from(hit) << j)
            }),
            2 => (0..count).fold(0u32, |mask, j| mask | (u32::from(self.cell(j, j)) << j)),
            _ => (0..count).fold(0u32, |mask, j| {
                let hit = (0..(count - j)).all(|k| self.cell(k, j + k));
                mask | (u32::from(hit) << j)
            }),
        }
    }
}

pub(crate) struct StringCompareOut {
    pub flags_bits: u64,
    pub index: u64,
    pub mask: [u8; 16],
}

pub(crate) fn evaluate(
    left: &[u8; 16],
    right: &[u8; 16],
    eax: u64,
    edx: u64,
    implicit: bool,
    control: u8,
) -> StringCompareOut {
    let word = control & 1 != 0;
    let count = if word { 8usize } else { 16usize };
    let (len_left, len_right) = if implicit {
        (implicit_length(left, word), implicit_length(right, word))
    } else {
        (explicit_length(eax, word), explicit_length(edx, word))
    };
    let matrix = Matrix {
        left,
        right,
        len_left,
        len_right,
        control,
    };
    let res1 = matrix.aggregate(count);
    let res2 = match (control >> 4) & 3 {
        1 => res1 ^ ((1u32 << count) - 1),
        3 => res1 ^ ((1u32 << len_right) - 1),
        _ => res1,
    };
    let flags_bits = u64::from(res2 != 0)
        | (u64::from(len_right < count) << 6)
        | (u64::from(len_left < count) << 7)
        | (u64::from(res2 & 1 != 0) << 11);
    let index = if res2 == 0 {
        count as u64
    } else if control & 0x40 == 0 {
        u64::from(res2.trailing_zeros())
    } else {
        u64::from(31 - res2.leading_zeros())
    };
    let mut mask = [0u8; 16];
    if control & 0x40 == 0 {
        mask[..2].copy_from_slice(&(res2 as u16).to_le_bytes());
    } else if word {
        for i in 0..8 {
            if (res2 >> i) & 1 != 0 {
                mask[i * 2] = 0xff;
                mask[i * 2 + 1] = 0xff;
            }
        }
    } else {
        for (i, byte) in mask.iter_mut().enumerate() {
            if (res2 >> i) & 1 != 0 {
                *byte = 0xff;
            }
        }
    }
    StringCompareOut {
        flags_bits,
        index,
        mask,
    }
}

pub(super) extern "C" fn helper_string_compare(frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[0];
    let control = (packed & 0xff) as u8;
    let left = ((packed >> 8) & 15) as usize;
    let right = (((packed >> 12) & 31) as usize).min(16);
    let implicit = (packed >> 17) & 1 != 0;
    let is_mask = (packed >> 18) & 1 != 0;
    let vex = (packed >> 19) & 1 != 0;
    let out = evaluate(
        &ctx.q[left],
        &ctx.q[right],
        ctx.gpr[0],
        ctx.gpr[2],
        implicit,
        control,
    );
    frame.flags = (frame.flags & !0x8d5) | out.flags_bits;
    frame.deferred = [0; 4];
    ctx.deferred = [0; 4];
    if is_mask {
        ctx.q[0] = out.mask;
        if vex {
            frame.q[16] = [0; 16];
        }
    } else {
        ctx.gpr[1] = out.index;
    }
    0
}
