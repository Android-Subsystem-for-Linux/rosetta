//! AES/PCLMUL 的独立软件模型、实际执行与非对齐内存验证。
use super::x64_fixture::Fixture;
use super::x64_simd::{CAPACITY, PC, SLOT, encoding, finish, state};
use super::*;
use crate::ir::{VectorCryptoBinary, VectorCryptoUnary};

fn execute(fixture: &mut Fixture, bytes: &[u8], before: &Frame) -> Frame {
    let code = fixture.crypto_code(PC, bytes);
    let mut actual = before.clone();
    assert_eq!(
        fixture.execute(&code, &mut actual),
        Stop::Boundary(ExitKind::Fallthrough)
    );
    actual
}

fn gf_mul(mut left: u8, mut right: u8) -> u8 {
    let mut result = 0;
    for _ in 0..8 {
        if right & 1 != 0 {
            result ^= left;
        }
        left = if left & 0x80 != 0 {
            (left << 1) ^ 0x1b
        } else {
            left << 1
        };
        right >>= 1;
    }
    result
}

fn gf_pow(mut value: u8, mut exponent: u16) -> u8 {
    let mut result = 1;
    while exponent != 0 {
        if exponent & 1 != 0 {
            result = gf_mul(result, value);
        }
        value = gf_mul(value, value);
        exponent >>= 1;
    }
    result
}

fn sbox(value: u8) -> u8 {
    if value == 0 {
        return 0x63;
    }
    let inverse = gf_pow(value, 254);
    inverse
        ^ inverse.rotate_left(1)
        ^ inverse.rotate_left(2)
        ^ inverse.rotate_left(3)
        ^ inverse.rotate_left(4)
        ^ 0x63
}

fn inverse_sbox(value: u8) -> u8 {
    (0..=u8::MAX)
        .find(|candidate| sbox(*candidate) == value)
        .unwrap()
}

fn sub_shift(source: [u8; 16], inverse: bool) -> [u8; 16] {
    core::array::from_fn(|index| {
        let column = index / 4;
        let row = index % 4;
        let from = if inverse {
            4 * ((column + 4 - row) % 4) + row
        } else {
            4 * ((column + row) % 4) + row
        };
        if inverse {
            inverse_sbox(source[from])
        } else {
            sbox(source[from])
        }
    })
}

fn mix_columns(source: [u8; 16], inverse: bool) -> [u8; 16] {
    const FORWARD: [[u8; 4]; 4] = [[2, 3, 1, 1], [1, 2, 3, 1], [1, 1, 2, 3], [3, 1, 1, 2]];
    const INVERSE: [[u8; 4]; 4] = [
        [14, 11, 13, 9],
        [9, 14, 11, 13],
        [13, 9, 14, 11],
        [11, 13, 9, 14],
    ];
    let matrix = if inverse { INVERSE } else { FORWARD };
    core::array::from_fn(|index| {
        let column = index / 4;
        let row = index % 4;
        (0..4).fold(0, |value, lane| {
            value ^ gf_mul(matrix[row][lane], source[column * 4 + lane])
        })
    })
}

fn binary_model(kind: VectorCryptoBinary, left: [u8; 16], right: [u8; 16]) -> [u8; 16] {
    match kind {
        VectorCryptoBinary::Encrypt { last } => {
            let mut result = sub_shift(left, false);
            if !last {
                result = mix_columns(result, false);
            }
            core::array::from_fn(|index| result[index] ^ right[index])
        }
        VectorCryptoBinary::Decrypt { last } => {
            let mut result = sub_shift(left, true);
            if !last {
                result = mix_columns(result, true);
            }
            core::array::from_fn(|index| result[index] ^ right[index])
        }
        VectorCryptoBinary::CarrylessMultiply {
            left_high,
            right_high,
        } => {
            let lane = |source: [u8; 16], high| {
                let start = if high { 8 } else { 0 };
                u64::from_le_bytes(source[start..start + 8].try_into().unwrap())
            };
            let left = lane(left, left_high);
            let right = lane(right, right_high);
            let mut result = 0_u128;
            for bit in 0..64 {
                if right & (1 << bit) != 0 {
                    result ^= u128::from(left) << bit;
                }
            }
            result.to_le_bytes()
        }
    }
}

fn unary_model(kind: VectorCryptoUnary, source: [u8; 16]) -> [u8; 16] {
    match kind {
        VectorCryptoUnary::InverseMixColumns => mix_columns(source, true),
        VectorCryptoUnary::KeyGenAssist(control) => {
            let mut result = [0; 16];
            for lane in [1, 3] {
                for byte in 0..4 {
                    result[(lane - 1) * 4 + byte] = sbox(source[lane * 4 + byte]);
                    result[lane * 4 + byte] = sbox(source[lane * 4 + (byte + 1) % 4]);
                }
                result[lane * 4] ^= control;
            }
            result
        }
    }
}

#[test]
fn aes_rounds_inverse_mix_and_keygen_match_software_model() {
    let left = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    let right = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ];
    let mut fixture = Fixture::new(CAPACITY);
    for kind in [
        VectorCryptoBinary::Encrypt { last: false },
        VectorCryptoBinary::Encrypt { last: true },
        VectorCryptoBinary::Decrypt { last: false },
        VectorCryptoBinary::Decrypt { last: true },
    ] {
        let mut before = state(&fixture);
        before.q[2] = left;
        before.q[3] = right;
        let opcode = match kind {
            VectorCryptoBinary::Encrypt { last: false } => 0x38dc,
            VectorCryptoBinary::Encrypt { last: true } => 0x38dd,
            VectorCryptoBinary::Decrypt { last: false } => 0x38de,
            _ => 0x38df,
        };
        let bytes = encoding(Some(0x66), opcode, 2, 3, false, false);
        let actual = execute(&mut fixture, &bytes, &before);
        let mut expected = finish(&before, bytes.len());
        expected.q[2] = binary_model(kind, left, right);
        assert_eq!(actual, expected, "kind={kind:?}");
    }
    for kind in [
        VectorCryptoUnary::InverseMixColumns,
        VectorCryptoUnary::KeyGenAssist(0),
        VectorCryptoUnary::KeyGenAssist(1),
        VectorCryptoUnary::KeyGenAssist(0x38),
        VectorCryptoUnary::KeyGenAssist(0xff),
    ] {
        let mut before = state(&fixture);
        before.q[4] = left;
        let opcode = if kind == VectorCryptoUnary::InverseMixColumns {
            0x38db
        } else {
            0x3adf
        };
        let mut bytes = encoding(Some(0x66), opcode, 5, 4, false, false);
        if let VectorCryptoUnary::KeyGenAssist(control) = kind {
            bytes.push(control);
        }
        let actual = execute(&mut fixture, &bytes, &before);
        let mut expected = finish(&before, bytes.len());
        expected.q[5] = unary_model(kind, left);
        assert_eq!(actual, expected, "kind={kind:?}");
    }
    let official = [
        0x11, 0x11, 0, 0, 0, 0, 0x11, 0x11, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ];
    let mut before = state(&fixture);
    before.q[4] = official;
    let mut bytes = encoding(Some(0x66), 0x3adf, 5, 4, false, false);
    bytes.push(1);
    let actual = execute(&mut fixture, &bytes, &before);
    let mut expected = finish(&before, bytes.len());
    expected.q[5] = unary_model(VectorCryptoUnary::KeyGenAssist(1), official);
    assert_eq!(actual, expected);
}

#[test]
fn carryless_multiply_covers_all_lane_selections() {
    let left = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    let right = [
        0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88,
    ];
    let mut fixture = Fixture::new(CAPACITY);
    for control in 0..4 {
        let kind = VectorCryptoBinary::CarrylessMultiply {
            left_high: control & 1 != 0,
            right_high: control & 2 != 0,
        };
        let mut before = state(&fixture);
        before.q[2] = left;
        before.q[3] = right;
        let mut bytes = encoding(Some(0x66), 0x3a44, 2, 3, false, false);
        bytes.push((control & 1) | ((control & 2) << 3));
        let actual = execute(&mut fixture, &bytes, &before);
        let mut expected = finish(&before, bytes.len());
        expected.q[2] = binary_model(kind, left, right);
        assert_eq!(actual, expected, "control={control}");
    }
}

#[test]
fn unaligned_crypto_memory_source_loads_before_destination_commit() {
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.gpr[3] = SLOT + 1;
    before.q[0] = [0x5a; 16];
    let source = core::array::from_fn(|index| (index as u8).wrapping_mul(29).wrapping_add(7));
    fixture.write_bytes((SLOT + 1) as usize, &source);
    let bytes = encoding(Some(0x66), 0x38dc, 0, 3, true, false);
    let actual = execute(&mut fixture, &bytes, &before);
    let mut expected = finish(&before, bytes.len());
    expected.q[0] = binary_model(
        VectorCryptoBinary::Encrypt { last: false },
        before.q[0],
        source,
    );
    assert_eq!(actual, expected);
}

#[test]
fn vex_crypto_zeroes_upper_ymm_and_disabled_crypto_emits_unsupported_boundary() {
    let left: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(17));
    let right: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(31).wrapping_add(5));
    let mut fixture = Fixture::new(CAPACITY);
    let mut before = state(&fixture);
    before.q[1] = left;
    before.q[3] = right;
    before.q[18] = [0xaa; 16];

    // VAESENC xmm2, xmm1, xmm3: C4 E2 71 DC D3
    let vaesenc = [0xc4, 0xe2, 0x71, 0xdc, 0xd3];
    let actual = execute(&mut fixture, &vaesenc, &before);
    let mut expected = finish(&before, vaesenc.len());
    expected.q[2] = binary_model(VectorCryptoBinary::Encrypt { last: false }, left, right);
    expected.q[18] = [0; 16];
    assert_eq!(actual, expected);

    // VPCLMULQDQ xmm2, xmm1, xmm3, 0x11: C4 E3 71 44 D3 11
    let vpclmul = [0xc4, 0xe3, 0x71, 0x44, 0xd3, 0x11];
    let actual = execute(&mut fixture, &vpclmul, &before);
    let mut expected = finish(&before, vpclmul.len());
    expected.q[2] = binary_model(
        VectorCryptoBinary::CarrylessMultiply {
            left_high: true,
            right_high: true,
        },
        left,
        right,
    );
    expected.q[18] = [0; 16];
    assert_eq!(actual, expected);

    // 未启用原生 AES/PMULL 时编译不报错，在指令处干净发出 UnsupportedInstruction 边界且不污染 YMM。
    for bytes in [&vaesenc[..], &vpclmul[..]] {
        let code = fixture.code(PC, bytes);
        let mut actual = before.clone();
        assert_eq!(
            fixture.execute(&code, &mut actual),
            Stop::Boundary(ExitKind::UnsupportedInstruction)
        );
        assert_eq!(actual.pc, PC);
        assert_eq!(actual.q[2], before.q[2]);
        assert_eq!(actual.q[18], before.q[18]);
    }
}
