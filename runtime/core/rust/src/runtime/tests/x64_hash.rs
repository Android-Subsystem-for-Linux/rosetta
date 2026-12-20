//! SHA1/SHA256 的独立轮函数模型与完整真机差分。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, encoding, finish, state};
use super::*;
use crate::ir::VectorHash;

fn rol(value: u32, bits: u32) -> u32 {
    value.rotate_left(bits)
}

fn ror(value: u32, bits: u32) -> u32 {
    value.rotate_right(bits)
}

fn sha1_nexte(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [b[0], b[1], b[2], b[3].wrapping_add(rol(a[3], 30))]
}

fn sha1_msg1(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let (w0, w1, w2, w3, w4, w5) = (a[3], a[2], a[1], a[0], b[3], b[2]);
    [w5 ^ w3, w4 ^ w2, w3 ^ w1, w2 ^ w0]
}

fn sha1_msg2(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let (w13, w14, w15) = (b[2], b[1], b[0]);
    let w16 = rol(a[3] ^ w13, 1);
    let w17 = rol(a[2] ^ w14, 1);
    let w18 = rol(a[1] ^ w15, 1);
    let w19 = rol(a[0] ^ w16, 1);
    [w19, w18, w17, w16]
}

fn sha256_theta0(value: u32) -> u32 {
    ror(value, 7) ^ ror(value, 18) ^ (value >> 3)
}

fn sha256_theta1(value: u32) -> u32 {
    ror(value, 17) ^ ror(value, 19) ^ (value >> 10)
}

fn sha256_msg1(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let (w4, w3, w2, w1, w0) = (b[0], a[3], a[2], a[1], a[0]);
    [
        w0.wrapping_add(sha256_theta0(w1)),
        w1.wrapping_add(sha256_theta0(w2)),
        w2.wrapping_add(sha256_theta0(w3)),
        w3.wrapping_add(sha256_theta0(w4)),
    ]
}

fn sha256_msg2(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let (w14, w15) = (b[2], b[3]);
    let w16 = a[0].wrapping_add(sha256_theta1(w14));
    let w17 = a[1].wrapping_add(sha256_theta1(w15));
    let w18 = a[2].wrapping_add(sha256_theta1(w16));
    let w19 = a[3].wrapping_add(sha256_theta1(w17));
    [w16, w17, w18, w19]
}

fn sha1_rounds(a: [u32; 4], b: [u32; 4], control: u8) -> [u32; 4] {
    let k = [0x5a82_7999, 0x6ed9_eba1, 0x8f1b_bcdc, 0xca62_c1d6][usize::from(control & 3)];
    let (mut aa, mut bb, mut cc, mut dd, mut ee) = (a[3], a[2], a[1], a[0], 0);
    for message in b.iter().rev() {
        let f = match control & 3 {
            0 => (bb & cc) ^ ((!bb) & dd),
            2 => (bb & cc) ^ (bb & dd) ^ (cc & dd),
            _ => bb ^ cc ^ dd,
        };
        let new_a = f
            .wrapping_add(rol(aa, 5))
            .wrapping_add(*message)
            .wrapping_add(ee)
            .wrapping_add(k);
        ee = dd;
        dd = cc;
        cc = rol(bb, 30);
        bb = aa;
        aa = new_a;
    }
    [dd, cc, bb, aa]
}

fn ch(e: u32, f: u32, g: u32) -> u32 {
    (e & f) ^ ((!e) & g)
}

fn maj(a: u32, b: u32, c: u32) -> u32 {
    (a & b) ^ (a & c) ^ (b & c)
}

fn sigma0(a: u32) -> u32 {
    ror(a, 2) ^ ror(a, 13) ^ ror(a, 22)
}

fn sigma1(e: u32) -> u32 {
    ror(e, 6) ^ ror(e, 11) ^ ror(e, 25)
}

fn sha256_rounds2(a: [u32; 4], b: [u32; 4], message: [u32; 4]) -> [u32; 4] {
    let (mut aa, mut bb, mut cc, mut dd) = (b[3], b[2], a[3], a[2]);
    let (mut ee, mut ff, mut gg, mut hh) = (b[1], b[0], a[1], a[0]);
    for word in message.iter().take(2) {
        let t1 = ch(ee, ff, gg)
            .wrapping_add(sigma1(ee))
            .wrapping_add(*word)
            .wrapping_add(hh);
        let new_a = t1.wrapping_add(maj(aa, bb, cc)).wrapping_add(sigma0(aa));
        let new_e = t1.wrapping_add(dd);
        hh = gg;
        gg = ff;
        ff = ee;
        ee = new_e;
        dd = cc;
        cc = bb;
        bb = aa;
        aa = new_a;
    }
    [ff, ee, bb, aa]
}

fn model(kind: VectorHash, a: [u32; 4], b: [u32; 4], third: [u32; 4]) -> [u32; 4] {
    match kind {
        VectorHash::Sha1Rounds(control) => sha1_rounds(a, b, control),
        VectorHash::Sha1Message1 => sha1_msg1(a, b),
        VectorHash::Sha1Message2 => sha1_msg2(a, b),
        VectorHash::Sha1NextE => sha1_nexte(a, b),
        VectorHash::Sha256Message1 => sha256_msg1(a, b),
        VectorHash::Sha256Message2 => sha256_msg2(a, b),
        VectorHash::Sha256Rounds2 => sha256_rounds2(a, b, third),
    }
}

fn bytes(words: [u32; 4]) -> [u8; 16] {
    let mut result = [0; 16];
    for (index, word) in words.into_iter().enumerate() {
        result[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    result
}

fn check(kind: VectorHash, opcode: u16, a: [u32; 4], b: [u32; 4], third: [u32; 4]) {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[2] = bytes(a);
    before.q[3] = bytes(b);
    before.q[0] = bytes(third);
    let mut code_bytes = encoding(None, opcode, 2, 3, false, false);
    if let VectorHash::Sha1Rounds(control) = kind {
        code_bytes.push(control);
    }
    let code = fixture.code(PC, &code_bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    let mut expected = finish(&before, code_bytes.len());
    expected.q[2] = bytes(model(kind, a, b, third));
    assert_eq!(actual, expected, "kind={kind:?}");
}

#[test]
fn sha1_rounds_and_messages_match_independent_models() {
    let a = [0, 0, 0, 0];
    let b = [1, 2, 3, 4];
    let c = [0x8000_0000, 0x0123_4567, 0, 0xffff_ffff];
    for (x, y) in [(a, b), (a, c), (b, c)] {
        for control in 0..4 {
            check(VectorHash::Sha1Rounds(control), 0x3acc, x, y, [0; 4]);
        }
        for (kind, opcode) in [
            (VectorHash::Sha1Message1, 0x38c9),
            (VectorHash::Sha1Message2, 0x38ca),
            (VectorHash::Sha1NextE, 0x38c8),
        ] {
            check(kind, opcode, x, y, [0; 4]);
        }
    }
}

#[test]
fn sha256_messages_and_rounds_match_independent_models() {
    let a = [0, 0, 0, 0];
    let b = [1, 2, 3, 4];
    let c = [0x8000_0000, 0x0123_4567, 0, 0xffff_ffff];
    for (x, y) in [(a, b), (a, c), (b, c)] {
        for (kind, opcode) in [
            (VectorHash::Sha256Message1, 0x38cc),
            (VectorHash::Sha256Message2, 0x38cd),
        ] {
            check(kind, opcode, x, y, [0; 4]);
        }
    }
    for (x, y) in [(a, b), (b, a), (c, b)] {
        check(VectorHash::Sha256Rounds2, 0x38cb, x, y, c);
    }
}
