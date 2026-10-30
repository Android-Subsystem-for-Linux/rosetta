//! x64 SHA1/SHA256 的共享操作描述。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VectorHash {
    Sha1Rounds(u8),
    Sha1Message1,
    Sha1Message2,
    Sha1NextE,
    Sha256Message1,
    Sha256Message2,
    Sha256Rounds2,
}
