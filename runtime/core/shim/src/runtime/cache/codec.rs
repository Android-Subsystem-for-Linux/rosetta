//! 持久缓存包信封编解码（`SHC2`）：XXH3-128 校验 + Zstd L3 静态 64 KiB 统一字典压缩。
//!
//! 信封布局：
//! - `codec = 0`（原样）：`[xxh3_128(16B) | 0u8 | raw_bytes]`
//! - `codec = 1`（Zstd+字典）：`[xxh3_128(16B) | 1u8 | raw_len(u32 LE, 4B) | magicless_zstd_body]`
//!
//! 校验和覆盖 `[codec | ...]` 全部字节，先验校验再分配与解压；若压缩后（含 4B `raw_len`）未严格
//! 小于原始载荷，自动回退 `codec = 0` 原样落盘。
#![forbid(unsafe_code)]

use super::store::MAX_PACKAGE;
use crate::backend::CachedPackage;
use rosetta_zstd::{CDict, DDict, compress_with_dict, decompress_with_dict};
use std::sync::OnceLock;

const ZSTD_LEVEL: i32 = 3;
const MIN_COMPRESS_BYTES: usize = 128;
pub(super) const CODEC_RAW: u8 = 0;
pub(super) const CODEC_ZSTD_DICT: u8 = 1;

static DICT_BYTES: &[u8] = include_bytes!("dict.zstd");
static CDICT: OnceLock<CDict> = OnceLock::new();
static DDICT: OnceLock<DDict> = OnceLock::new();

fn cdict() -> &'static CDict {
    CDICT.get_or_init(|| CDict::new(DICT_BYTES, ZSTD_LEVEL).expect("static zstd CDict"))
}

fn ddict() -> &'static DDict {
    DDICT.get_or_init(|| DDict::new(DICT_BYTES).expect("static zstd DDict"))
}

pub(super) fn encode_envelope(package: &CachedPackage) -> Result<Vec<u8>, postcard::Error> {
    let raw = package.to_bytes()?;
    Ok(encode_raw_bytes(&raw))
}

pub(super) fn encode_raw_bytes(raw: &[u8]) -> Vec<u8> {
    if raw.len() >= MIN_COMPRESS_BYTES
        && let Ok(raw_len) = u32::try_from(raw.len())
        && let Ok(compressed) = compress_with_dict(cdict(), raw)
        && 4 + compressed.len() < raw.len()
    {
        let mut envelope = Vec::with_capacity(21 + compressed.len());
        envelope.resize(16, 0);
        envelope.push(CODEC_ZSTD_DICT);
        envelope.extend_from_slice(&raw_len.to_le_bytes());
        envelope.extend_from_slice(&compressed);
        let checksum = xxhash_rust::xxh3::xxh3_128(&envelope[16..]);
        envelope[..16].copy_from_slice(&checksum.to_le_bytes());
        return envelope;
    }
    let mut envelope = Vec::with_capacity(17 + raw.len());
    envelope.resize(16, 0);
    envelope.push(CODEC_RAW);
    envelope.extend_from_slice(raw);
    let checksum = xxhash_rust::xxh3::xxh3_128(&envelope[16..]);
    envelope[..16].copy_from_slice(&checksum.to_le_bytes());
    envelope
}

pub(super) fn decode_envelope(bytes: &[u8]) -> Result<CachedPackage, &'static str> {
    let (checksum, content) = bytes
        .split_at_checked(16)
        .ok_or("invalid cached package envelope")?;
    if u128::from_le_bytes(checksum.try_into().expect("sixteen byte checksum"))
        != xxhash_rust::xxh3::xxh3_128(content)
    {
        return Err("cached package checksum mismatch");
    }
    let (&codec, body) = content
        .split_first()
        .ok_or("invalid cached package codec")?;
    match codec {
        CODEC_RAW => CachedPackage::from_bytes(body),
        CODEC_ZSTD_DICT => {
            let (raw_len_bytes, compressed) = body
                .split_at_checked(4)
                .ok_or("invalid compressed cached package header")?;
            let raw_len =
                u32::from_le_bytes(raw_len_bytes.try_into().expect("four byte raw length"))
                    as usize;
            if raw_len > MAX_PACKAGE {
                return Err("compressed cached package exceeds max size");
            }
            let raw = decompress_with_dict(ddict(), compressed, raw_len)
                .map_err(|_| "cached package decompression failed")?;
            CachedPackage::from_bytes(&raw)
        }
        _ => Err("unsupported cached package codec"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::Compiler,
        source::{Isa, Source},
        target::{A64Features, Target},
    };

    fn target() -> Target {
        let features = A64Features::new(false, false);
        Target::new(features, features).unwrap()
    }

    #[test]
    fn shc2_compresses_packages_falls_back_to_raw_and_rejects_corrupt_envelopes() {
        let mut words: Vec<u32> = (0..32u32)
            .map(|i| 0x9100_0000 | ((i & 0x3f) << 10))
            .collect();
        words.push(0xd65f_03c0);
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let compiled =
            Compiler::compile(Source::new(Isa::A64, 0x1000, bytes).unwrap(), target()).unwrap();
        let recovery = compiled.encode_recovery().unwrap();
        let package = CachedPackage::from_compiled(compiled, recovery).unwrap();
        let raw = package.to_bytes().unwrap();
        let envelope = encode_envelope(&package).unwrap();
        assert_eq!(envelope[16], CODEC_ZSTD_DICT);
        assert!(envelope.len() < raw.len());
        assert_eq!(decode_envelope(&envelope).unwrap(), package);

        // 极小或不可压缩载荷自动回退 CODEC_RAW，保证零负优化。
        let tiny = encode_raw_bytes(&[0x5a; 32]);
        assert_eq!(tiny[16], CODEC_RAW);
        assert_eq!(tiny.len(), 17 + 32);
        let mut pseudo_random = vec![0u8; 256];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for byte in &mut pseudo_random {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        let incompressible = encode_raw_bytes(&pseudo_random);
        assert_eq!(incompressible[16], CODEC_RAW);
        assert_eq!(incompressible.len(), 17 + pseudo_random.len());

        // 篡改载荷、未知 codec、超限 raw_len 与长度不匹配必须全部被拒绝。
        let mut bad_sum = envelope.clone();
        *bad_sum.last_mut().unwrap() ^= 1;
        assert_eq!(
            decode_envelope(&bad_sum).err(),
            Some("cached package checksum mismatch")
        );
        let seal = |content: &[u8]| {
            let mut out = Vec::with_capacity(16 + content.len());
            out.extend_from_slice(&xxhash_rust::xxh3::xxh3_128(content).to_le_bytes());
            out.extend_from_slice(content);
            out
        };
        assert_eq!(
            decode_envelope(&seal(&[99u8, 0, 0])).err(),
            Some("unsupported cached package codec")
        );
        let mut huge_len = vec![CODEC_ZSTD_DICT];
        huge_len.extend_from_slice(&((MAX_PACKAGE as u32) + 1).to_le_bytes());
        huge_len.extend_from_slice(&envelope[21..]);
        assert_eq!(
            decode_envelope(&seal(&huge_len)).err(),
            Some("compressed cached package exceeds max size")
        );
        let mut wrong_len = vec![CODEC_ZSTD_DICT];
        wrong_len.extend_from_slice(&((raw.len() as u32) + 8).to_le_bytes());
        wrong_len.extend_from_slice(&envelope[21..]);
        assert_eq!(
            decode_envelope(&seal(&wrong_len)).err(),
            Some("cached package decompression failed")
        );
    }
}
