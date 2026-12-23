//! 官方 Zstd Seekable Format（`contrib/seekable_format/zstd_seekable_compression_format.md`）
//! 索引表与 skippable frame 编解码。

use thiserror::Error;

/// Zstd Seekable Skippable Frame 魔数（`ZSTD_MAGIC_SKIPPABLE_START + 0xE`）。
pub const SKIPPABLE_MAGIC: u32 = 0x184D_2A5E;
/// Zstd Seekable Footer 魔数。
pub const SEEKABLE_MAGIC: u32 = 0x8F92_EAB1;
/// Skippable Frame 头长度（4B magic + 4B payload size）。
pub const SKIPPABLE_HEADER_LEN: usize = 8;
/// Seek Table Footer 长度（4B num_frames + 1B descriptor + 4B seekable_magic）。
pub const FOOTER_LEN: usize = 9;
/// 最小合法 Seekable 归档长度（0 帧时的空 skippable frame）。
pub const MIN_ARCHIVE_LEN: u64 = (SKIPPABLE_HEADER_LEN + FOOTER_LEN) as u64;
/// 单帧最大允许解压字节数（16 MiB，防止畸形索引表触发 OOM）。
pub const MAX_FRAME_DECOMPRESSED_BYTES: u32 = 16 * 1024 * 1024;
/// Seek Table Skippable Frame 最大允许字节数（64 MiB）。
pub const MAX_SEEK_TABLE_BYTES: u64 = 64 * 1024 * 1024;

const DESCRIPTOR_CHECKSUM_FLAG: u8 = 0x80;
const DESCRIPTOR_RESERVED_MASK: u8 = 0x7C;

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SeekableError {
    #[error("seekable zstd archive too small: {size} bytes (min {MIN_ARCHIVE_LEN})")]
    ArchiveTooSmall { size: u64 },
    #[error("invalid seekable footer magic: 0x{actual:08x} (expected 0x{SEEKABLE_MAGIC:08x})")]
    InvalidFooterMagic { actual: u32 },
    #[error("non-zero reserved bits in seek table descriptor: 0x{descriptor:02x}")]
    InvalidDescriptor { descriptor: u8 },
    #[error(
        "invalid seek table skippable magic: 0x{actual:08x} (expected 0x{SKIPPABLE_MAGIC:08x})"
    )]
    InvalidSkippableMagic { actual: u32 },
    #[error("seek table size mismatch: header={header_size} bytes, expected={expected_size} bytes")]
    SkippableSizeMismatch {
        header_size: u32,
        expected_size: u32,
    },
    #[error(
        "seek table exceeds archive bounds or limit: table={table_bytes}, archive={archive_bytes}"
    )]
    TableOutOfBounds {
        table_bytes: u64,
        archive_bytes: u64,
    },
    #[error("seek table frame {frame} has zero compressed size")]
    ZeroCompressedFrame { frame: u32 },
    #[error(
        "seek table frame {frame} decompressed size {size} exceeds limit {MAX_FRAME_DECOMPRESSED_BYTES}"
    )]
    FrameTooLarge { frame: u32, size: u32 },
    #[error("seek table compressed sum {sum} does not match data section {expected}")]
    CompressedSizeMismatch { sum: u64, expected: u64 },
    #[error("seek table offset arithmetic overflow")]
    Overflow,
}

/// 编码 seek table 时的单帧大小描述。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekFrameEntry {
    pub compressed_size: u32,
    pub decompressed_size: u32,
}

/// 解析后的尾部元数据，用于定位完整的 skippable frame 区间。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekTableFooter {
    pub num_frames: u32,
    pub has_checksum: bool,
    pub skippable_offset: u64,
    pub skippable_payload_size: u32,
    pub skippable_total_size: usize,
}

impl SeekTableFooter {
    pub fn parse(
        footer: &[u8; FOOTER_LEN],
        total_compressed_len: u64,
    ) -> Result<Self, SeekableError> {
        if total_compressed_len < MIN_ARCHIVE_LEN {
            return Err(SeekableError::ArchiveTooSmall {
                size: total_compressed_len,
            });
        }
        let num_frames = u32::from_le_bytes([footer[0], footer[1], footer[2], footer[3]]);
        let descriptor = footer[4];
        let magic = u32::from_le_bytes([footer[5], footer[6], footer[7], footer[8]]);
        if magic != SEEKABLE_MAGIC {
            return Err(SeekableError::InvalidFooterMagic { actual: magic });
        }
        if descriptor & DESCRIPTOR_RESERVED_MASK != 0 {
            return Err(SeekableError::InvalidDescriptor { descriptor });
        }
        let has_checksum = descriptor & DESCRIPTOR_CHECKSUM_FLAG != 0;
        let entry_size: u64 = if has_checksum { 12 } else { 8 };
        let entries_bytes = u64::from(num_frames)
            .checked_mul(entry_size)
            .ok_or(SeekableError::Overflow)?;
        let payload_u64 = entries_bytes
            .checked_add(FOOTER_LEN as u64)
            .ok_or(SeekableError::Overflow)?;
        let skippable_payload_size =
            u32::try_from(payload_u64).map_err(|_| SeekableError::TableOutOfBounds {
                table_bytes: payload_u64,
                archive_bytes: total_compressed_len,
            })?;
        let total_u64 = payload_u64
            .checked_add(SKIPPABLE_HEADER_LEN as u64)
            .ok_or(SeekableError::Overflow)?;
        if total_u64 > total_compressed_len || total_u64 > MAX_SEEK_TABLE_BYTES {
            return Err(SeekableError::TableOutOfBounds {
                table_bytes: total_u64,
                archive_bytes: total_compressed_len,
            });
        }
        let skippable_total_size =
            usize::try_from(total_u64).map_err(|_| SeekableError::Overflow)?;
        Ok(Self {
            num_frames,
            has_checksum,
            skippable_offset: total_compressed_len - total_u64,
            skippable_payload_size,
            skippable_total_size,
        })
    }
}

/// 已预计算偏移前缀和的单帧元数据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeekFrameSpan {
    pub compressed_offset: u64,
    pub decompressed_offset: u64,
    pub compressed_size: u32,
    pub decompressed_size: u32,
}

impl SeekFrameSpan {
    #[inline]
    pub fn decompressed_end(self) -> u64 {
        self.decompressed_offset + u64::from(self.decompressed_size)
    }
}

/// 经过完整边界与偏移校验的只读 Zstd Seekable 索引表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeekTable {
    frames: Vec<SeekFrameSpan>,
    uncompressed_size: u64,
}

impl SeekTable {
    /// 校验并解析完整 skippable frame 字节（范围 `[footer.skippable_offset .. total_compressed_len]`）。
    pub fn parse_skippable_frame(
        footer: SeekTableFooter,
        skippable: &[u8],
    ) -> Result<Self, SeekableError> {
        if skippable.len() != footer.skippable_total_size {
            return Err(SeekableError::TableOutOfBounds {
                table_bytes: skippable.len() as u64,
                archive_bytes: footer.skippable_total_size as u64,
            });
        }
        let magic = u32::from_le_bytes([skippable[0], skippable[1], skippable[2], skippable[3]]);
        if magic != SKIPPABLE_MAGIC {
            return Err(SeekableError::InvalidSkippableMagic { actual: magic });
        }
        let header_size =
            u32::from_le_bytes([skippable[4], skippable[5], skippable[6], skippable[7]]);
        if header_size != footer.skippable_payload_size {
            return Err(SeekableError::SkippableSizeMismatch {
                header_size,
                expected_size: footer.skippable_payload_size,
            });
        }

        let entry_size = if footer.has_checksum { 12 } else { 8 };
        let count = footer.num_frames as usize;
        let mut frames = Vec::with_capacity(count);
        let mut comp_off: u64 = 0;
        let mut decomp_off: u64 = 0;
        let entries = &skippable[SKIPPABLE_HEADER_LEN..skippable.len() - FOOTER_LEN];
        for (idx, chunk) in entries.chunks_exact(entry_size).enumerate() {
            let compressed_size = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let decompressed_size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            if compressed_size == 0 {
                return Err(SeekableError::ZeroCompressedFrame { frame: idx as u32 });
            }
            if decompressed_size > MAX_FRAME_DECOMPRESSED_BYTES {
                return Err(SeekableError::FrameTooLarge {
                    frame: idx as u32,
                    size: decompressed_size,
                });
            }
            let next_comp = comp_off
                .checked_add(u64::from(compressed_size))
                .ok_or(SeekableError::Overflow)?;
            let next_decomp = decomp_off
                .checked_add(u64::from(decompressed_size))
                .ok_or(SeekableError::Overflow)?;
            frames.push(SeekFrameSpan {
                compressed_offset: comp_off,
                decompressed_offset: decomp_off,
                compressed_size,
                decompressed_size,
            });
            comp_off = next_comp;
            decomp_off = next_decomp;
        }
        if comp_off != footer.skippable_offset {
            return Err(SeekableError::CompressedSizeMismatch {
                sum: comp_off,
                expected: footer.skippable_offset,
            });
        }
        Ok(Self {
            frames,
            uncompressed_size: decomp_off,
        })
    }

    /// 将单帧大小序列编码为标准 Zstd Seekable Skippable Frame（无逐帧校验和，8B/entry）。
    pub fn encode_skippable_frame(entries: &[SeekFrameEntry]) -> Result<Vec<u8>, SeekableError> {
        let num_frames = u32::try_from(entries.len()).map_err(|_| SeekableError::Overflow)?;
        let payload_u64 = u64::from(num_frames)
            .checked_mul(8)
            .and_then(|v| v.checked_add(FOOTER_LEN as u64))
            .ok_or(SeekableError::Overflow)?;
        let payload_size = u32::try_from(payload_u64).map_err(|_| SeekableError::Overflow)?;
        let total = SKIPPABLE_HEADER_LEN
            .checked_add(payload_size as usize)
            .ok_or(SeekableError::Overflow)?;

        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&SKIPPABLE_MAGIC.to_le_bytes());
        out.extend_from_slice(&payload_size.to_le_bytes());
        for (idx, entry) in entries.iter().enumerate() {
            if entry.compressed_size == 0 {
                return Err(SeekableError::ZeroCompressedFrame { frame: idx as u32 });
            }
            if entry.decompressed_size > MAX_FRAME_DECOMPRESSED_BYTES {
                return Err(SeekableError::FrameTooLarge {
                    frame: idx as u32,
                    size: entry.decompressed_size,
                });
            }
            out.extend_from_slice(&entry.compressed_size.to_le_bytes());
            out.extend_from_slice(&entry.decompressed_size.to_le_bytes());
        }
        out.extend_from_slice(&num_frames.to_le_bytes());
        out.push(0u8);
        out.extend_from_slice(&SEEKABLE_MAGIC.to_le_bytes());
        Ok(out)
    }

    #[inline]
    pub fn uncompressed_size(&self) -> u64 {
        self.uncompressed_size
    }

    #[inline]
    pub fn frames(&self) -> &[SeekFrameSpan] {
        &self.frames
    }

    /// 二分查找包含解压偏移 `offset` 的帧索引；若 `offset >= uncompressed_size` 返回 `None`。
    pub fn locate_frame(&self, offset: u64) -> Option<usize> {
        if offset >= self.uncompressed_size {
            return None;
        }
        let idx = self
            .frames
            .partition_point(|span| span.decompressed_end() <= offset);
        (idx < self.frames.len()).then_some(idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FrameCompressor, FrameDecompressor};
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn pack_in_memory(raw: &[u8], frame_size: usize, level: i32) -> Vec<u8> {
        let mut comp = FrameCompressor::new(level).unwrap();
        let mut archive = Vec::new();
        let mut entries = Vec::new();
        let mut frame_buf = Vec::new();
        for chunk in raw.chunks(frame_size) {
            comp.compress_into(chunk, &mut frame_buf).unwrap();
            entries.push(SeekFrameEntry {
                compressed_size: u32::try_from(frame_buf.len()).unwrap(),
                decompressed_size: u32::try_from(chunk.len()).unwrap(),
            });
            archive.extend_from_slice(&frame_buf);
        }
        let table = SeekTable::encode_skippable_frame(&entries).unwrap();
        archive.extend_from_slice(&table);
        archive
    }

    fn parse_in_memory(archive: &[u8]) -> Result<SeekTable, SeekableError> {
        let len = archive.len() as u64;
        if len < MIN_ARCHIVE_LEN {
            return Err(SeekableError::ArchiveTooSmall { size: len });
        }
        let footer_bytes: [u8; FOOTER_LEN] =
            archive[archive.len() - FOOTER_LEN..].try_into().unwrap();
        let footer = SeekTableFooter::parse(&footer_bytes, len)?;
        let start = footer.skippable_offset as usize;
        SeekTable::parse_skippable_frame(footer, &archive[start..])
    }

    #[test]
    fn round_trip_empty_single_and_multi_frame_and_cli_compat() {
        let mut payload = Vec::with_capacity(300_000);
        for i in 0..75_000u32 {
            payload.extend_from_slice(&i.wrapping_mul(2654435761).to_le_bytes());
        }

        for raw in [b"".as_slice(), b"hello seekable".as_slice(), &payload] {
            let archive = pack_in_memory(raw, 65_536, 3);
            let table = parse_in_memory(&archive).unwrap();
            assert_eq!(table.uncompressed_size(), raw.len() as u64);

            let mut dec = FrameDecompressor::new().unwrap();
            let mut restored = Vec::with_capacity(raw.len());
            let mut frame_out = Vec::new();
            for span in table.frames() {
                let start = span.compressed_offset as usize;
                let end = start + span.compressed_size as usize;
                dec.decompress_exact(
                    &archive[start..end],
                    &mut frame_out,
                    span.decompressed_size as usize,
                )
                .unwrap();
                restored.extend_from_slice(&frame_out);
            }
            assert_eq!(restored, raw);

            // Verify binary compatibility with upstream `zstd -d`.
            if let Ok(cli) = std::env::var("ZSTD_CLI") {
                let mut child = Command::new(cli)
                    .args(["-d", "-c"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                child.stdin.take().unwrap().write_all(&archive).unwrap();
                let output = child.wait_with_output().unwrap();
                assert!(
                    output.status.success(),
                    "zstd_cli -d failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(output.stdout, raw);
            }
        }
    }

    #[test]
    fn locate_frame_covers_boundaries_and_eof() {
        let raw = vec![0xABu8; 1000];
        let archive = pack_in_memory(&raw, 400, 1);
        let table = parse_in_memory(&archive).unwrap();
        assert_eq!(table.frames().len(), 3);
        assert_eq!(table.locate_frame(0), Some(0));
        assert_eq!(table.locate_frame(399), Some(0));
        assert_eq!(table.locate_frame(400), Some(1));
        assert_eq!(table.locate_frame(799), Some(1));
        assert_eq!(table.locate_frame(800), Some(2));
        assert_eq!(table.locate_frame(999), Some(2));
        assert_eq!(table.locate_frame(1000), None);
        assert_eq!(table.locate_frame(u64::MAX), None);
    }

    #[test]
    fn rejects_corrupted_footer_descriptor_and_mismatched_sizes() {
        let raw = vec![0x42u8; 5000];
        let archive = pack_in_memory(&raw, 2048, 1);

        // Truncated archive.
        assert!(matches!(
            parse_in_memory(&archive[..10]),
            Err(SeekableError::ArchiveTooSmall { .. })
        ));

        // Bad footer magic.
        let mut bad_magic = archive.clone();
        *bad_magic.last_mut().unwrap() ^= 0xFF;
        assert!(matches!(
            parse_in_memory(&bad_magic),
            Err(SeekableError::InvalidFooterMagic { .. })
        ));

        // Non-zero reserved bit in descriptor.
        let mut bad_desc = archive.clone();
        let desc_idx = bad_desc.len() - 5;
        bad_desc[desc_idx] |= 0x04;
        assert!(matches!(
            parse_in_memory(&bad_desc),
            Err(SeekableError::InvalidDescriptor { .. })
        ));

        // Corrupt skippable header magic.
        let footer = SeekTableFooter::parse(
            archive[archive.len() - FOOTER_LEN..].try_into().unwrap(),
            archive.len() as u64,
        )
        .unwrap();
        let mut bad_skip = archive.clone();
        bad_skip[footer.skippable_offset as usize] ^= 0xFF;
        assert!(matches!(
            parse_in_memory(&bad_skip),
            Err(SeekableError::InvalidSkippableMagic { .. })
        ));

        // Corrupt compressed frame entry size so sum != skippable_offset.
        let mut bad_sum = archive;
        bad_sum[footer.skippable_offset as usize + SKIPPABLE_HEADER_LEN] ^= 0x01;
        assert!(matches!(
            parse_in_memory(&bad_sum),
            Err(SeekableError::CompressedSizeMismatch { .. })
        ));
    }

    #[test]
    fn frame_decompressor_recovers_after_corrupt_frame() {
        let raw = vec![0x33u8; 4096];
        let mut comp = FrameCompressor::new(3).unwrap();
        let mut compressed = Vec::new();
        comp.compress_into(&raw, &mut compressed).unwrap();

        let mut dec = FrameDecompressor::new().unwrap();
        let mut out = Vec::new();
        let mut bad = compressed.clone();
        bad[6] ^= 0xFF;
        assert!(dec.decompress_exact(&bad, &mut out, raw.len()).is_err());
        assert!(
            dec.decompress_exact(&compressed, &mut out, raw.len() + 1)
                .is_err()
        );

        dec.decompress_exact(&compressed, &mut out, raw.len())
            .unwrap();
        assert_eq!(out, raw);
    }
}
