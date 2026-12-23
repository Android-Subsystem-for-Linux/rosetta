//! Random-access Zstd Seekable Format reader backed by `pread` over an owned file descriptor slice
//! (e.g. an APK `AssetFileDescriptor`) and `libzstd.so` via `asl-zstd`.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};

use asl_foundation::sync::lock_unpoison;
use asl_zstd::FrameDecompressor;
use asl_zstd::seekable::{FOOTER_LEN, MIN_ARCHIVE_LEN, SeekFrameSpan, SeekTable, SeekTableFooter};
use rustix::io::{Errno, fcntl_dupfd_cloexec, pread, write};
use thiserror::Error;

const MAX_CACHE_FRAMES: u32 = 64;

#[derive(Debug, Error, uniffi::Error)]
pub enum SeekableZstdError {
    #[error("Invalid seekable zstd argument: {detail}")]
    InvalidArgument { detail: String },
    #[error("Corrupt seekable zstd archive: {detail}")]
    Corrupt { detail: String },
    #[error("Seekable zstd I/O error (errno={errno}): {detail}")]
    Io { errno: i32, detail: String },
}

struct CacheSlot {
    frame_idx: usize,
    last_used: u64,
    data: Vec<u8>,
}

struct ActiveReader {
    fd: OwnedFd,
    base_offset: u64,
    decompressor: FrameDecompressor,
    comp_buf: Vec<u8>,
    cache: Vec<CacheSlot>,
    cache_capacity: usize,
    clock: u64,
}

impl ActiveReader {
    fn load_frame(
        &mut self,
        frame_idx: usize,
        span: SeekFrameSpan,
    ) -> Result<&[u8], SeekableZstdError> {
        if let Some(pos) = self
            .cache
            .iter()
            .position(|slot| slot.frame_idx == frame_idx)
        {
            self.clock = self.clock.wrapping_add(1);
            self.cache[pos].last_used = self.clock;
            return Ok(&self.cache[pos].data);
        }

        let slot_pos = if self.cache.len() < self.cache_capacity {
            self.cache.push(CacheSlot {
                frame_idx: usize::MAX,
                last_used: 0,
                data: Vec::new(),
            });
            self.cache.len() - 1
        } else {
            self.cache
                .iter()
                .enumerate()
                .min_by_key(|(_, slot)| slot.last_used)
                .map_or(0, |(idx, _)| idx)
        };

        // Mark slot invalid before mutating so a failed read/decompress never leaves stale data.
        self.cache[slot_pos].frame_idx = usize::MAX;
        let comp_len = span.compressed_size as usize;
        self.comp_buf.resize(comp_len, 0);
        let file_offset = self
            .base_offset
            .checked_add(span.compressed_offset)
            .ok_or_else(|| SeekableZstdError::Corrupt {
                detail: format!("frame {frame_idx} file offset overflow"),
            })?;
        pread_exact(&self.fd, file_offset, &mut self.comp_buf)?;

        let expected = span.decompressed_size as usize;
        self.decompressor
            .decompress_exact(&self.comp_buf, &mut self.cache[slot_pos].data, expected)
            .map_err(|err| SeekableZstdError::Corrupt {
                detail: format!(
                    "decompress frame {frame_idx} (comp_off={}, comp_len={comp_len}, decomp_len={expected}): {err}",
                    span.compressed_offset
                ),
            })?;

        self.clock = self.clock.wrapping_add(1);
        self.cache[slot_pos].frame_idx = frame_idx;
        self.cache[slot_pos].last_used = self.clock;
        Ok(&self.cache[slot_pos].data)
    }
}

#[derive(uniffi::Object)]
pub struct NativeSeekableZstd {
    table: SeekTable,
    state: Mutex<ActiveReader>,
}

#[uniffi::export]
impl NativeSeekableZstd {
    /// Duplicates borrowed `fd` (with `O_CLOEXEC`), validates the Zstd Seekable Format index over
    /// `[offset .. offset + length)`, and retains a small fixed-slot LRU frame cache.
    #[uniffi::constructor]
    pub fn open(
        fd: i32,
        offset: u64,
        length: u64,
        cache_frames: u32,
    ) -> Result<Arc<Self>, SeekableZstdError> {
        if fd < 0 {
            return Err(SeekableZstdError::InvalidArgument {
                detail: format!("negative fd {fd}"),
            });
        }
        if cache_frames == 0 || cache_frames > MAX_CACHE_FRAMES {
            return Err(SeekableZstdError::InvalidArgument {
                detail: format!("cache_frames {cache_frames} out of range 1..={MAX_CACHE_FRAMES}"),
            });
        }
        let end = offset
            .checked_add(length)
            .ok_or_else(|| SeekableZstdError::InvalidArgument {
                detail: format!("offset {offset} + length {length} overflows u64"),
            })?;
        if end > i64::MAX as u64 {
            return Err(SeekableZstdError::InvalidArgument {
                detail: format!("slice end {end} exceeds off_t range"),
            });
        }
        if length < MIN_ARCHIVE_LEN {
            return Err(SeekableZstdError::Corrupt {
                detail: format!("archive length {length} smaller than minimum {MIN_ARCHIVE_LEN}"),
            });
        }

        let owned_fd = dup_borrowed_fd(fd)?;
        let mut footer_bytes = [0u8; FOOTER_LEN];
        let footer_offset = offset + length - FOOTER_LEN as u64;
        pread_exact(&owned_fd, footer_offset, &mut footer_bytes)?;
        let footer = SeekTableFooter::parse(&footer_bytes, length).map_err(|err| {
            SeekableZstdError::Corrupt {
                detail: format!("parse footer (offset={offset}, length={length}): {err}"),
            }
        })?;

        let mut skippable = vec![0u8; footer.skippable_total_size];
        pread_exact(&owned_fd, offset + footer.skippable_offset, &mut skippable)?;
        let table = SeekTable::parse_skippable_frame(footer, &skippable).map_err(|err| {
            SeekableZstdError::Corrupt {
                detail: format!("parse seek table (offset={offset}, length={length}): {err}"),
            }
        })?;

        let decompressor = FrameDecompressor::new().map_err(|err| SeekableZstdError::Io {
            errno: libc::ENOMEM,
            detail: format!("create FrameDecompressor: {err}"),
        })?;

        Ok(Arc::new(Self {
            table,
            state: Mutex::new(ActiveReader {
                fd: owned_fd,
                base_offset: offset,
                decompressor,
                comp_buf: Vec::new(),
                cache: Vec::with_capacity(cache_frames as usize),
                cache_capacity: cache_frames as usize,
                clock: 0,
            }),
        }))
    }

    pub fn uncompressed_size(&self) -> u64 {
        self.table.uncompressed_size()
    }

    /// Reads decompressed bytes starting at logical `offset` directly into `dst`.
    /// Returns the number of bytes written (`0` at or beyond EOF).
    pub fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<u32, SeekableZstdError> {
        let mut active = lock_unpoison(&self.state);
        let total_size = self.table.uncompressed_size();
        if dst.is_empty() || offset >= total_size {
            return Ok(0);
        }
        let max_len = usize::try_from(total_size - offset).unwrap_or(usize::MAX);
        let to_read = dst.len().min(max_len);
        let Some(mut frame_idx) = self.table.locate_frame(offset) else {
            return Ok(0);
        };

        let frames = self.table.frames();
        let mut written = 0usize;
        let mut cur_off = offset;
        while written < to_read {
            while frame_idx < frames.len() && frames[frame_idx].decompressed_size == 0 {
                frame_idx += 1;
            }
            if frame_idx >= frames.len() {
                break;
            }
            let span = frames[frame_idx];
            let frame_data = active.load_frame(frame_idx, span)?;
            let within = (cur_off - span.decompressed_offset) as usize;
            let take = (frame_data.len() - within).min(to_read - written);
            dst[written..written + take].copy_from_slice(&frame_data[within..within + take]);
            written += take;
            cur_off += take as u64;
            frame_idx += 1;
        }
        u32::try_from(written).map_err(|_| SeekableZstdError::InvalidArgument {
            detail: format!("read_at output length {written} exceeds u32"),
        })
    }

    /// Sequentially decompresses the full archive into borrowed writable descriptor `dst_fd`.
    /// Uses a single transient frame buffer so the random-access LRU cache stays untouched.
    pub fn decompress_to_fd(&self, dst_fd: i32) -> Result<u64, SeekableZstdError> {
        if dst_fd < 0 {
            return Err(SeekableZstdError::InvalidArgument {
                detail: format!("negative dst_fd {dst_fd}"),
            });
        }
        let mut guard = lock_unpoison(&self.state);
        let active = &mut *guard;
        let mut frame_out = Vec::new();
        let mut total_written: u64 = 0;

        for (idx, span) in self.table.frames().iter().enumerate() {
            if span.decompressed_size == 0 {
                continue;
            }
            let comp_len = span.compressed_size as usize;
            active.comp_buf.resize(comp_len, 0);
            let file_offset = active
                .base_offset
                .checked_add(span.compressed_offset)
                .ok_or_else(|| SeekableZstdError::Corrupt {
                    detail: format!("frame {idx} file offset overflow"),
                })?;
            pread_exact(&active.fd, file_offset, &mut active.comp_buf)?;

            let expected = span.decompressed_size as usize;
            active
                .decompressor
                .decompress_exact(&active.comp_buf, &mut frame_out, expected)
                .map_err(|err| SeekableZstdError::Corrupt {
                    detail: format!(
                        "decompress frame {idx} (comp_off={}, comp_len={comp_len}, decomp_len={expected}): {err}",
                        span.compressed_offset
                    ),
                })?;
            write_all_borrowed_fd(dst_fd, &frame_out)?;
            total_written += frame_out.len() as u64;
        }
        Ok(total_written)
    }
}

#[allow(
    unsafe_code,
    reason = "Borrow raw integer FD across UniFFI boundary solely for immediate fcntl_dupfd_cloexec"
)]
fn dup_borrowed_fd(raw_fd: i32) -> Result<OwnedFd, SeekableZstdError> {
    // SAFETY: Caller guarantees `raw_fd` is an open file descriptor for the duration of `open`.
    let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
    fcntl_dupfd_cloexec(borrowed, 0).map_err(|err| SeekableZstdError::Io {
        errno: err.raw_os_error(),
        detail: format!("F_DUPFD_CLOEXEC fd={raw_fd}: {err}"),
    })
}

#[allow(
    unsafe_code,
    reason = "Borrow raw writable FD across UniFFI boundary for synchronous write_all"
)]
fn write_all_borrowed_fd(raw_fd: i32, mut data: &[u8]) -> Result<(), SeekableZstdError> {
    // SAFETY: Caller guarantees `raw_fd` remains open and writable for the duration of `decompress_to_fd`.
    let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
    while !data.is_empty() {
        match write(borrowed, data) {
            Ok(0) => {
                return Err(SeekableZstdError::Io {
                    errno: libc::EIO,
                    detail: format!("short write (0 bytes) to fd={raw_fd}"),
                });
            }
            Ok(n) => data = &data[n..],
            Err(Errno::INTR) => continue,
            Err(err) => {
                return Err(SeekableZstdError::Io {
                    errno: err.raw_os_error(),
                    detail: format!("write fd={raw_fd}: {err}"),
                });
            }
        }
    }
    Ok(())
}

fn pread_exact(fd: &OwnedFd, mut offset: u64, mut dst: &mut [u8]) -> Result<(), SeekableZstdError> {
    while !dst.is_empty() {
        match pread(fd.as_fd(), &mut *dst, offset) {
            Ok(0) => {
                return Err(SeekableZstdError::Corrupt {
                    detail: format!(
                        "unexpected EOF at file offset {offset} ({} bytes remaining)",
                        dst.len()
                    ),
                });
            }
            Ok(n) => {
                offset += n as u64;
                dst = &mut dst[n..];
            }
            Err(Errno::INTR) => continue,
            Err(err) => {
                return Err(SeekableZstdError::Io {
                    errno: err.raw_os_error(),
                    detail: format!("pread offset={offset} len={}: {err}", dst.len()),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use asl_zstd::FrameCompressor;
    use asl_zstd::seekable::SeekFrameEntry;
    use rustix::fs::{MemfdFlags, memfd_create};
    use std::os::fd::AsRawFd;

    fn make_seekable_bytes(raw: &[u8], frame_size: usize) -> Vec<u8> {
        let mut comp = FrameCompressor::new(3).unwrap();
        let mut archive = Vec::new();
        let mut entries = Vec::new();
        let mut frame = Vec::new();
        for chunk in raw.chunks(frame_size) {
            comp.compress_into(chunk, &mut frame).unwrap();
            entries.push(SeekFrameEntry {
                compressed_size: u32::try_from(frame.len()).unwrap(),
                decompressed_size: u32::try_from(chunk.len()).unwrap(),
            });
            archive.extend_from_slice(&frame);
        }
        let table = SeekTable::encode_skippable_frame(&entries).unwrap();
        archive.extend_from_slice(&table);
        archive
    }

    fn memfd_with_bytes(data: &[u8]) -> OwnedFd {
        let fd = memfd_create(c"seekable-zstd-test", MemfdFlags::CLOEXEC).unwrap();
        write_all_borrowed_fd(fd.as_raw_fd(), data).unwrap();
        fd
    }

    #[test]
    fn sliced_random_reads_lru_eviction_and_decompress_to_fd() {
        let mut payload = Vec::with_capacity(200_000);
        for i in 0..50_000u32 {
            payload.extend_from_slice(&i.wrapping_mul(2654435761).to_le_bytes());
        }
        let archive = make_seekable_bytes(&payload, 32 * 1024);

        // Wrap archive inside a synthetic APK container with non-zero prefix and trailing bytes.
        let prefix = vec![0xEEu8; 4096 + 137];
        let suffix = vec![0xDDu8; 512];
        let mut container = Vec::with_capacity(prefix.len() + archive.len() + suffix.len());
        container.extend_from_slice(&prefix);
        container.extend_from_slice(&archive);
        container.extend_from_slice(&suffix);

        let src_fd = memfd_with_bytes(&container);
        let reader = NativeSeekableZstd::open(
            src_fd.as_raw_fd(),
            prefix.len() as u64,
            archive.len() as u64,
            2,
        )
        .unwrap();
        // Original caller FD can be dropped immediately after open().
        drop(src_fd);

        assert_eq!(reader.uncompressed_size(), payload.len() as u64);

        // Cross-frame, tail, EOF, and LRU-churning random reads.
        let ranges = [
            (0usize, 17usize),
            (32 * 1024 - 13, 64),
            (32 * 1024 - 100, 70_000),
            (payload.len() - 50, 128),
            (payload.len(), 32),
            (1024, 4096),
            (160_000, 32_768),
            (0, 4096),
        ];
        for (off, req_len) in ranges {
            let mut buf = vec![0u8; req_len];
            let n = reader.read_at(off as u64, &mut buf).unwrap() as usize;
            let expected_end = (off + req_len).min(payload.len());
            let expected = if off >= payload.len() {
                &[][..]
            } else {
                &payload[off..expected_end]
            };
            assert_eq!(n, expected.len(), "offset={off} req={req_len}");
            assert_eq!(&buf[..n], expected, "offset={off} req={req_len}");
        }

        // Full sequential decompression into another FD.
        let dst_fd = memfd_create(c"seekable-zstd-out", MemfdFlags::CLOEXEC).unwrap();
        let written = reader.decompress_to_fd(dst_fd.as_raw_fd()).unwrap();
        assert_eq!(written, payload.len() as u64);
        let mut restored = vec![0u8; payload.len()];
        pread_exact(&dst_fd, 0, &mut restored).unwrap();
        assert_eq!(restored, payload);
    }

    #[test]
    fn corrupt_frame_reports_error_and_does_not_poison_other_frames() {
        let payload = vec![0x5Au8; 96 * 1024];
        let mut archive = make_seekable_bytes(&payload, 32 * 1024);
        // Flip a byte inside the first frame's payload (after 4B zstd magic).
        archive[10] ^= 0xFF;

        let fd = memfd_with_bytes(&archive);
        let reader = NativeSeekableZstd::open(fd.as_raw_fd(), 0, archive.len() as u64, 2).unwrap();

        let mut buf = [0u8; 64];
        assert!(matches!(
            reader.read_at(0, &mut buf),
            Err(SeekableZstdError::Corrupt { .. })
        ));
        // Second frame must still decode cleanly (slot invalidation + DCtx reset).
        let n = reader.read_at(32 * 1024, &mut buf).unwrap() as usize;
        assert_eq!(n, 64);
        assert_eq!(&buf[..n], &payload[32 * 1024..32 * 1024 + 64]);
    }
}
