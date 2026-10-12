//! 磁盘缓存包:可移植发射物的不可变集合,postcard 编码。
#![forbid(unsafe_code)]

use super::*;

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub(super) struct Record {
    pub(super) offset: u16,
    pub(super) emission: Emission,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Bundle {
    pub(super) records: Vec<Record>,
}
impl Bundle {
    pub(super) fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }
    pub(super) fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_BYTES {
            return Err("oversized bundle");
        }
        let bundle: Self = postcard::from_bytes(bytes).map_err(|_| "invalid bundle")?;
        if bundle.records.len() > MAX_RECORDS {
            return Err("too many bundle records");
        }
        for record in &bundle.records {
            if record.offset >= 4096 || record.offset & 3 != 0 || record.emission.guest_pc.0 != 0 {
                return Err("invalid portable entry");
            }
            if record.emission.tier == CodeTier::Profiling {
                return Err("transient profiling code cannot be imported");
            }
            record.emission.validate()?;
        }
        Ok(bundle)
    }
}
