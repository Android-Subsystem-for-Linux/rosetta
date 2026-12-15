//! 持久缓存包信封编解码（`SHC2`）：XXH3-128 校验与编码标记，与存储层解耦。
#![forbid(unsafe_code)]

use crate::backend::CachedPackage;

const CODEC_RAW: u8 = 0;

pub(super) fn encode_envelope(package: &CachedPackage) -> Result<Vec<u8>, postcard::Error> {
    let raw = package.to_bytes()?;
    let mut envelope = Vec::with_capacity(17 + raw.len());
    envelope.resize(16, 0);
    envelope.push(CODEC_RAW);
    envelope.extend_from_slice(&raw);
    let checksum = xxhash_rust::xxh3::xxh3_128(&envelope[16..]);
    envelope[..16].copy_from_slice(&checksum.to_le_bytes());
    Ok(envelope)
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
        _ => Err("unsupported cached package codec"),
    }
}
