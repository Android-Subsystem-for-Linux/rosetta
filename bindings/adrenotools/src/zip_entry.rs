//! Locator for uncompressed (`STORED`) entries inside APK/ZIP and ZIP64 archives backed by the
//! `zip` crate (`default-features = false`). Used to compute the exact `[data_offset, data_offset +
//! size)` byte range of a native `.so` inside an installed Split APK for `/proc/self/maps`
//! verification.

use std::fs::File;
use std::path::Path;
use zip::{CompressionMethod, ZipArchive};

/// Exact byte range `[data_offset, data_offset + size)` of a `STORED` entry's payload inside a
/// ZIP/APK archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipEntryRange {
    pub data_offset: u64,
    pub size: u64,
}

impl ZipEntryRange {
    /// Returns the exclusive end offset `data_offset + size`.
    pub fn end_offset(self) -> u64 {
        self.data_offset + self.size
    }

    /// Returns `(data_offset, data_offset + size)` for `/proc/self/maps` offset verification.
    pub fn as_range(self) -> (u64, u64) {
        (self.data_offset, self.end_offset())
    }
}

/// Locates `entry_path` inside `apk_path` and returns its verified raw payload byte range.
///
/// Delegates EOCD/comment scanning, APK Signing Block tolerance, ZIP64 handling, and Local File
/// Header offset calculation to `zip::ZipArchive`, while rejecting encrypted entries, non-`STORED`
/// entries, GP bit 3 (Data Descriptor) entries, zero-length entries, and overflowing or
/// out-of-bounds ranges.
pub fn locate_stored_zip_entry(apk_path: &Path, entry_path: &str) -> Result<ZipEntryRange, String> {
    if entry_path.is_empty() {
        return Err("ZIP entry path must not be empty".into());
    }
    let file = File::open(apk_path)
        .map_err(|e| format!("failed to open archive '{}': {e}", apk_path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("failed to stat archive '{}': {e}", apk_path.display()))?
        .len();
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("failed to open ZIP archive '{}': {e}", apk_path.display()))?;
    let entry = archive.by_name(entry_path).map_err(|e| {
        format!(
            "ZIP entry '{entry_path}' unavailable in '{}': {e}",
            apk_path.display()
        )
    })?;

    if entry.encrypted() {
        return Err(format!("ZIP entry '{entry_path}' is encrypted"));
    }
    if entry.compression() != CompressionMethod::Stored {
        return Err(format!(
            "ZIP entry '{entry_path}' is not STORED (method={:?})",
            entry.compression()
        ));
    }
    if entry.flags().is_using_data_descriptor() {
        return Err(format!(
            "ZIP entry '{entry_path}' sets GP bit 3 Data Descriptor"
        ));
    }
    let size = entry.size();
    if size == 0 {
        return Err(format!("ZIP entry '{entry_path}' is empty (size == 0)"));
    }
    if entry.compressed_size() != size {
        return Err(format!(
            "STORED ZIP entry '{entry_path}' has mismatched compressed ({}) and uncompressed ({size}) sizes",
            entry.compressed_size()
        ));
    }
    let data_offset = entry
        .data_start()
        .ok_or_else(|| format!("ZIP entry '{entry_path}' missing local file header data offset"))?;
    let data_end = data_offset
        .checked_add(size)
        .ok_or_else(|| format!("ZIP entry '{entry_path}' offset + size overflow"))?;
    if data_end > file_len {
        return Err(format!(
            "ZIP entry '{entry_path}' range [0x{data_offset:x}, 0x{data_end:x}) exceeds archive size (0x{file_len:x})"
        ));
    }
    Ok(ZipEntryRange { data_offset, size })
}

#[cfg(test)]
mod tests {
    use super::locate_stored_zip_entry;
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    struct TempZip(PathBuf);

    impl TempZip {
        fn write(tag: &str, bytes: &[u8]) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "asl-adrenotools-zip-{tag}-{}-{id}.apk",
                std::process::id()
            ));
            std::fs::write(&path, bytes).expect("write temp zip");
            Self(path)
        }
    }

    impl Drop for TempZip {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn write_stored_zip(
        entries: &[(&str, &[u8], SimpleFileOptions)],
        comment: Option<&str>,
    ) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for &(name, data, opts) in entries {
            writer.start_file(name, opts).expect("start_file");
            writer.write_all(data).expect("write_all");
        }
        if let Some(text) = comment {
            writer.set_comment(text).expect("set_comment");
        }
        writer.finish().expect("finish zip").into_inner()
    }

    fn patch_entry_headers(bytes: &mut [u8], gp_flags: Option<u16>, method: Option<u16>) {
        // Patch the first Local File Header (`PK\x03\x04`) and first Central Directory entry (`PK\x01\x02`).
        let lfh = bytes
            .windows(4)
            .position(|w| w == b"PK\x03\x04")
            .expect("LFH signature");
        let cd = bytes
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("CD signature");
        if let Some(flags) = gp_flags {
            bytes[lfh + 6..lfh + 8].copy_from_slice(&flags.to_le_bytes());
            bytes[cd + 8..cd + 10].copy_from_slice(&flags.to_le_bytes());
        }
        if let Some(m) = method {
            bytes[lfh + 8..lfh + 10].copy_from_slice(&m.to_le_bytes());
            bytes[cd + 10..cd + 12].copy_from_slice(&m.to_le_bytes());
        }
    }

    #[test]
    fn locates_16k_aligned_stored_entry_with_comment_containing_fake_eocd() {
        let payload = b"\x7fELFturnip-driver";
        let aligned = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .with_android_alignment(16_384);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let bytes = write_stored_zip(
            &[
                ("AndroidManifest.xml", b"manifest", stored),
                ("lib/arm64-v8a/libvulkan_freedreno.so", payload, aligned),
            ],
            Some("padding PK\x05\x06 fake eocd tail"),
        );
        let zip = TempZip::write("aligned", &bytes);

        let range = locate_stored_zip_entry(&zip.0, "lib/arm64-v8a/libvulkan_freedreno.so")
            .expect("locate aligned driver");
        assert_eq!(range.data_offset % 16_384, 0);
        assert_eq!(range.size, payload.len() as u64);
        let (start, end) = range.as_range();
        assert_eq!(&bytes[start as usize..end as usize], payload);
    }

    #[test]
    fn locates_zip64_stored_entry() {
        let payload = b"\x7fELFpanvk-zip64";
        let zip64 = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        let bytes = write_stored_zip(
            &[("lib/arm64-v8a/libvulkan_panfrost.so", payload, zip64)],
            None,
        );
        let zip = TempZip::write("zip64", &bytes);

        let range = locate_stored_zip_entry(&zip.0, "lib/arm64-v8a/libvulkan_panfrost.so")
            .expect("locate zip64 driver");
        assert_eq!(range.size, payload.len() as u64);
        let (start, end) = range.as_range();
        assert_eq!(&bytes[start as usize..end as usize], payload);
    }

    #[test]
    fn locates_stored_entry_with_apk_signing_block_before_central_directory() {
        let payload = b"\x7fELFradv-xclipse";
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let raw = write_stored_zip(
            &[("lib/arm64-v8a/libvulkan_radeon.so", payload, stored)],
            None,
        );

        // Insert a synthetic APK Signing Block between entry payload and Central Directory,
        // shifting EOCD's cd_offset forward by the signing block length.
        let cd_pos = raw
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .expect("CD signature");
        let eocd_pos = raw
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .expect("EOCD signature");
        let mut sig_block = vec![0u8; 4096];
        sig_block[4080..].copy_from_slice(b"APK Sig Block 42");

        let mut apk = Vec::with_capacity(raw.len() + sig_block.len());
        apk.extend_from_slice(&raw[..cd_pos]);
        apk.extend_from_slice(&sig_block);
        apk.extend_from_slice(&raw[cd_pos..]);
        let new_eocd = eocd_pos + sig_block.len();
        let new_cd_offset = (cd_pos + sig_block.len()) as u32;
        apk[new_eocd + 16..new_eocd + 20].copy_from_slice(&new_cd_offset.to_le_bytes());

        let zip = TempZip::write("apk-sig", &apk);
        let range = locate_stored_zip_entry(&zip.0, "lib/arm64-v8a/libvulkan_radeon.so")
            .expect("locate driver in APK with signing block");
        assert_eq!(range.size, payload.len() as u64);
        let (start, end) = range.as_range();
        assert_eq!(&apk[start as usize..end as usize], payload);
    }

    #[test]
    fn rejects_empty_missing_compressed_encrypted_and_data_descriptor_entries() {
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        let empty_bytes = write_stored_zip(&[("lib/arm64-v8a/empty.so", b"", stored)], None);
        let empty_zip = TempZip::write("empty", &empty_bytes);
        assert!(locate_stored_zip_entry(&empty_zip.0, "lib/arm64-v8a/empty.so").is_err());
        assert!(locate_stored_zip_entry(&empty_zip.0, "lib/arm64-v8a/missing.so").is_err());

        let mut deflated_bytes = write_stored_zip(
            &[("lib/arm64-v8a/deflated.so", b"compressed", stored)],
            None,
        );
        patch_entry_headers(&mut deflated_bytes, None, Some(8));
        let deflated_zip = TempZip::write("deflated", &deflated_bytes);
        assert!(locate_stored_zip_entry(&deflated_zip.0, "lib/arm64-v8a/deflated.so").is_err());

        let mut encrypted_bytes =
            write_stored_zip(&[("lib/arm64-v8a/encrypted.so", b"secret", stored)], None);
        patch_entry_headers(&mut encrypted_bytes, Some(0x0001), None);
        let encrypted_zip = TempZip::write("encrypted", &encrypted_bytes);
        assert!(locate_stored_zip_entry(&encrypted_zip.0, "lib/arm64-v8a/encrypted.so").is_err());

        let mut dd_bytes = write_stored_zip(&[("lib/arm64-v8a/dd.so", b"streamed", stored)], None);
        patch_entry_headers(&mut dd_bytes, Some(0x0008), None);
        let dd_zip = TempZip::write("dd", &dd_bytes);
        let err = locate_stored_zip_entry(&dd_zip.0, "lib/arm64-v8a/dd.so")
            .expect_err("expected Data Descriptor rejection");
        assert!(err.contains("Data Descriptor"), "unexpected error: {err}");
    }
}
