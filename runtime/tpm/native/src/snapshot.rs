//! TPM 2.0 snapshot binary framing and standard lifecycle command builders.

use asl_libtpms::TpmSnapshot;
use tpm2_protocol::{
    TpmWriter,
    data::{TpmSt, TpmSu},
    frame::{TpmShutdownCommand, TpmStartupCommand, tpm_marshal_command},
};

const SNAPSHOT_MAGIC: &[u8; 4] = b"TSNP";
const SNAPSHOT_VERSION: u32 = 1;
const SNAPSHOT_HEADER_BYTES: usize = 20;

/// Maximum accepted snapshot plaintext/ciphertext size (4 MiB) to bound memory use.
pub const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;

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
        + snapshot.permanent.len()
        + snapshot.volatile.len()
        + snapshot.save_state.len();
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
        .saturating_add(perm_len)
        .saturating_add(vol_len)
        .saturating_add(save_len);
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

/// Extracts the big-endian `TPM_RC` from a raw TPM 2.0 response frame.
pub fn response_code(resp: &[u8]) -> Option<u32> {
    if resp.len() < 10 {
        return None;
    }
    Some(u32::from_be_bytes(resp[6..10].try_into().ok()?))
}
