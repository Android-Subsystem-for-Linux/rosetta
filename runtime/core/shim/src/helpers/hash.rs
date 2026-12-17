//! x86 SHA1 / SHA256 标量轮函数与消息调度纯 Rust Helper。
use super::HelperContext;
use crate::{ir::VectorHash, state::Frame};

pub(crate) fn encode_args(
    kind: VectorHash,
    destination: u8,
    left: u8,
    right: u8,
    third: u8,
) -> u64 {
    let op = match kind {
        VectorHash::Sha1Rounds(control) => u64::from(control & 3),
        VectorHash::Sha1Message1 => 4,
        VectorHash::Sha1Message2 => 5,
        VectorHash::Sha1NextE => 6,
        VectorHash::Sha256Message1 => 7,
        VectorHash::Sha256Message2 => 8,
        VectorHash::Sha256Rounds2 => 9,
    };
    op | (u64::from(destination & 15) << 4)
        | (u64::from(left & 15) << 8)
        | (u64::from(right.min(16)) << 12)
        | (u64::from(third & 15) << 17)
}

fn load_words(bytes: [u8; 16]) -> [u32; 4] {
    [
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
    ]
}

fn store_words(words: [u32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (index, word) in words.into_iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn sha1_rounds(a: [u32; 4], b: [u32; 4], control: u32) -> [u32; 4] {
    const K: [u32; 4] = [0x5a82_7999, 0x6ed9_eba1, 0x8f1b_bcdc, 0xca62_c1d6];
    let k = K[(control & 3) as usize];
    let (mut aa, mut bb, mut cc, mut dd, mut ee) = (a[3], a[2], a[1], a[0], 0u32);
    for &message in b.iter().rev() {
        let f = match control & 3 {
            0 => (bb & cc) ^ ((!bb) & dd),
            2 => (bb & cc) ^ (bb & dd) ^ (cc & dd),
            _ => bb ^ cc ^ dd,
        };
        let next = f
            .wrapping_add(aa.rotate_left(5))
            .wrapping_add(message)
            .wrapping_add(ee)
            .wrapping_add(k);
        ee = dd;
        dd = cc;
        cc = bb.rotate_left(30);
        bb = aa;
        aa = next;
    }
    [dd, cc, bb, aa]
}

fn sha256_theta0(x: u32) -> u32 {
    x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3)
}

fn sha256_theta1(x: u32) -> u32 {
    x.rotate_right(17) ^ x.rotate_right(19) ^ (x >> 10)
}

fn sha256_rounds2(a: [u32; 4], b: [u32; 4], message: [u32; 4]) -> [u32; 4] {
    let (mut aa, mut bb, mut cc, mut dd) = (b[3], b[2], a[3], a[2]);
    let (mut ee, mut ff, mut gg, mut hh) = (b[1], b[0], a[1], a[0]);
    for &word in &message[..2] {
        let ch = (ee & ff) ^ ((!ee) & gg);
        let s1 = ee.rotate_right(6) ^ ee.rotate_right(11) ^ ee.rotate_right(25);
        let t1 = ch.wrapping_add(s1).wrapping_add(word).wrapping_add(hh);
        let maj = (aa & bb) ^ (aa & cc) ^ (bb & cc);
        let s0 = aa.rotate_right(2) ^ aa.rotate_right(13) ^ aa.rotate_right(22);
        let next_a = t1.wrapping_add(maj).wrapping_add(s0);
        let next_e = t1.wrapping_add(dd);
        hh = gg;
        gg = ff;
        ff = ee;
        ee = next_e;
        dd = cc;
        cc = bb;
        bb = aa;
        aa = next_a;
    }
    [ff, ee, bb, aa]
}

pub(crate) fn evaluate(op: u32, left: [u8; 16], right: [u8; 16], third: [u8; 16]) -> [u8; 16] {
    let a = load_words(left);
    let b = load_words(right);
    let words = match op {
        0..=3 => sha1_rounds(a, b, op),
        4 => [b[2] ^ a[0], b[3] ^ a[1], a[0] ^ a[2], a[1] ^ a[3]],
        5 => {
            let w16 = (a[3] ^ b[2]).rotate_left(1);
            let w17 = (a[2] ^ b[1]).rotate_left(1);
            let w18 = (a[1] ^ b[0]).rotate_left(1);
            let w19 = (a[0] ^ w16).rotate_left(1);
            [w19, w18, w17, w16]
        }
        6 => [b[0], b[1], b[2], b[3].wrapping_add(a[3].rotate_left(30))],
        7 => [
            a[0].wrapping_add(sha256_theta0(a[1])),
            a[1].wrapping_add(sha256_theta0(a[2])),
            a[2].wrapping_add(sha256_theta0(a[3])),
            a[3].wrapping_add(sha256_theta0(b[0])),
        ],
        8 => {
            let w16 = a[0].wrapping_add(sha256_theta1(b[2]));
            let w17 = a[1].wrapping_add(sha256_theta1(b[3]));
            let w18 = a[2].wrapping_add(sha256_theta1(w16));
            let w19 = a[3].wrapping_add(sha256_theta1(w17));
            [w16, w17, w18, w19]
        }
        _ => sha256_rounds2(a, b, load_words(third)),
    };
    store_words(words)
}

pub(super) extern "C" fn helper_hash(_frame: &mut Frame, ctx: &mut HelperContext) -> u64 {
    let packed = ctx.scratch[0];
    let op = (packed & 15) as u32;
    let destination = ((packed >> 4) & 15) as usize;
    let left = ((packed >> 8) & 15) as usize;
    let right = (((packed >> 12) & 31) as usize).min(16);
    let third = ((packed >> 17) & 15) as usize;
    ctx.q[destination] = evaluate(op, ctx.q[left], ctx.q[right], ctx.q[third]);
    0
}
