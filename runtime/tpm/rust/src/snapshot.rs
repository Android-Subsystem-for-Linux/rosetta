//! TPM 2.0 snapshot binary framing and standard lifecycle command builders.

use asl_libtpms::TpmSnapshot;
use tpm2_protocol::{
    TpmWriter,
    data::{TpmSt, TpmSu},
    frame::{TpmResponse, TpmShutdownCommand, TpmStartupCommand, tpm_marshal_command},
};

const SNAPSHOT_MAGIC: &[u8; 4] = b"TSNP";
const SNAPSHOT_VERSION: u32 = 1;
const SNAPSHOT_HEADER_BYTES: usize = 20;

/// Maximum accepted sealed snapshot size (4 MiB) to bound memory use.
pub const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
/// `KeyStoreEnvelope` framing overhead: 4B magic + 1B version + 1B ivLen + 12B IV + 16B GCM tag.
const ENVELOPE_OVERHEAD_BYTES: usize = 34;
/// Maximum plaintext snapshot payload accepted before sealing so the sealed blob fits in 4 MiB.
pub const MAX_SNAPSHOT_PLAINTEXT_BYTES: usize = MAX_SNAPSHOT_BYTES - ENVELOPE_OVERHEAD_BYTES;

#[derive(Debug, thiserror::Error)]
pub enum SnapshotCodecError {
    #[error("snapshot blob too short ({len} bytes)")]
    TooShort { len: usize },
    #[error("invalid snapshot magic")]
    BadMagic,
    #[error("unsupported snapshot version {version}")]
    UnsupportedVersion { version: u32 },
    #[error("snapshot payload size mismatch: expected {expected} bytes, got {actual}")]
    LengthMismatch { expected: usize, actual: usize },
    #[error("snapshot missing required permanent or volatile TPM state")]
    MissingRequiredState,
    #[error("snapshot section length exceeds u32::MAX")]
    SectionTooLarge,
    #[error("snapshot size {actual} bytes exceeds maximum {max} bytes")]
    TooLarge { actual: usize, max: usize },
}

/// Serializes `PERMANENT + VOLATILE + SAVE_STATE` into the plaintext snapshot envelope
/// prior to encryption under AndroidKeyStore's global checkpoint key.
pub fn encode_snapshot(snapshot: &TpmSnapshot) -> Result<Vec<u8>, SnapshotCodecError> {
    if snapshot.permanent.is_empty() || snapshot.volatile.is_empty() {
        return Err(SnapshotCodecError::MissingRequiredState);
    }
    let perm_len =
        u32::try_from(snapshot.permanent.len()).map_err(|_| SnapshotCodecError::SectionTooLarge)?;
    let vol_len =
        u32::try_from(snapshot.volatile.len()).map_err(|_| SnapshotCodecError::SectionTooLarge)?;
    let save_len = u32::try_from(snapshot.save_state.len())
        .map_err(|_| SnapshotCodecError::SectionTooLarge)?;

    let total = SNAPSHOT_HEADER_BYTES
        .checked_add(snapshot.permanent.len())
        .and_then(|n| n.checked_add(snapshot.volatile.len()))
        .and_then(|n| n.checked_add(snapshot.save_state.len()))
        .ok_or(SnapshotCodecError::SectionTooLarge)?;
    if total > MAX_SNAPSHOT_PLAINTEXT_BYTES {
        return Err(SnapshotCodecError::TooLarge {
            actual: total,
            max: MAX_SNAPSHOT_PLAINTEXT_BYTES,
        });
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
    out.extend_from_slice(&perm_len.to_le_bytes());
    out.extend_from_slice(&vol_len.to_le_bytes());
    out.extend_from_slice(&save_len.to_le_bytes());
    out.extend_from_slice(&snapshot.permanent);
    out.extend_from_slice(&snapshot.volatile);
    out.extend_from_slice(&snapshot.save_state);
    Ok(out)
}

/// Decodes and validates a decrypted snapshot envelope into `TpmSnapshot`.
pub fn decode_snapshot(bytes: &[u8]) -> Result<TpmSnapshot, SnapshotCodecError> {
    if bytes.len() < SNAPSHOT_HEADER_BYTES {
        return Err(SnapshotCodecError::TooShort { len: bytes.len() });
    }
    if &bytes[0..4] != SNAPSHOT_MAGIC {
        return Err(SnapshotCodecError::BadMagic);
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if version != SNAPSHOT_VERSION {
        return Err(SnapshotCodecError::UnsupportedVersion { version });
    }
    let perm_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let vol_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let save_len = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    if perm_len == 0 || vol_len == 0 {
        return Err(SnapshotCodecError::MissingRequiredState);
    }
    let expected = SNAPSHOT_HEADER_BYTES
        .checked_add(perm_len)
        .and_then(|n| n.checked_add(vol_len))
        .and_then(|n| n.checked_add(save_len))
        .ok_or(SnapshotCodecError::SectionTooLarge)?;
    if bytes.len() != expected {
        return Err(SnapshotCodecError::LengthMismatch {
            expected,
            actual: bytes.len(),
        });
    }
    let perm_end = SNAPSHOT_HEADER_BYTES + perm_len;
    let vol_end = perm_end + vol_len;
    Ok(TpmSnapshot {
        permanent: bytes[SNAPSHOT_HEADER_BYTES..perm_end].to_vec(),
        volatile: bytes[perm_end..vol_end].to_vec(),
        save_state: bytes[vol_end..].to_vec(),
    })
}

/// Marshals `TPM2_Startup(TPM_SU_CLEAR)` using `tpm2-protocol`.
pub fn build_startup_clear_command() -> Vec<u8> {
    let mut buf = [0u8; 32];
    let mut writer = TpmWriter::new(&mut buf);
    let cmd = TpmStartupCommand {
        handles: [],
        startup_type: TpmSu::Clear,
    };
    tpm_marshal_command(&cmd, TpmSt::NoSessions, &[], &mut writer)
        .expect("TPM2_Startup fits in 32 bytes");
    let len = writer.len();
    buf[..len].to_vec()
}

/// Marshals `TPM2_Shutdown(TPM_SU_CLEAR)` using `tpm2-protocol`.
pub fn build_shutdown_clear_command() -> Vec<u8> {
    let mut buf = [0u8; 32];
    let mut writer = TpmWriter::new(&mut buf);
    let cmd = TpmShutdownCommand {
        handles: [],
        shutdown_type: TpmSu::Clear,
    };
    tpm_marshal_command(&cmd, TpmSt::NoSessions, &[], &mut writer)
        .expect("TPM2_Shutdown fits in 32 bytes");
    let len = writer.len();
    buf[..len].to_vec()
}

/// Extracts the big-endian `TPM_RC` from a raw TPM 2.0 response frame via `tpm2-protocol`.
pub fn response_code(resp: &[u8]) -> Option<u32> {
    let (view, _) = TpmResponse::cast_prefix(resp).ok()?;
    view.rc().ok().map(tpm2_protocol::data::TpmRc::value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_snapshot_rejects_oversized_plaintext_before_allocation() {
        let snap = TpmSnapshot {
            permanent: vec![1u8; MAX_SNAPSHOT_PLAINTEXT_BYTES],
            volatile: vec![2u8; 1],
            save_state: Vec::new(),
        };
        assert!(matches!(
            encode_snapshot(&snap),
            Err(SnapshotCodecError::TooLarge { .. })
        ));
    }

    #[test]
    fn decode_snapshot_rejects_length_overflow() {
        let mut buf = Vec::with_capacity(SNAPSHOT_HEADER_BYTES);
        buf.extend_from_slice(SNAPSHOT_MAGIC);
        buf.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        // Check on 32-bit or 64-bit: either SectionTooLarge (overflow) or LengthMismatch.
        assert!(matches!(
            decode_snapshot(&buf),
            Err(SnapshotCodecError::SectionTooLarge | SnapshotCodecError::LengthMismatch { .. })
        ));
    }
}
