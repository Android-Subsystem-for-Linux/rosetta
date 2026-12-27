//! Read-only host EROFS reader backed by `erofs-rs` over a bounded file descriptor slice
//! (such as an uncompressed `ZIP_STORED` APK `AssetFileDescriptor`).

use std::future::Future;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use erofs_rs::r#async::EroFS as AsyncEroFS;
use erofs_rs::backend::AsyncImage;
use erofs_rs::types::{Inode, SuperBlock};
use thiserror::Error;

use crate::fd_slice::{self, FdReadError};

const MAX_SYMLINK_DEPTH: usize = 40;
const EXTRACT_CHUNK_BYTES: usize = 64 * 1024;
const INODE_COMPACT_SIZE: u64 = 32;
const INODE_EXTENDED_SIZE: u64 = 64;
const INODE_RAW_BLKADDR_OFFSET: usize = 16;
const INODE_FMT_EXTENDED: u16 = 0x0001;
const INODE_FMT_LAYOUT_MASK: u16 = 0x000e;
const INODE_FMT_NLINK_1_WIDE: u16 = 0x0010;
const LAYOUT_FLAT_PLAIN: u16 = 0;
const LAYOUT_FLAT_INLINE: u16 = 2;
const FEATURE_INCOMPAT_DEVICE_TABLE: u32 = 0x0008;
const FEATURE_INCOMPAT_48BIT: u32 = 0x0080;
const NID_METABOX: u64 = 1u64 << 63;
const XATTR_HEADER_SIZE: u64 = 12;
const XATTR_ENTRY_SIZE: u64 = 4;

#[derive(Debug, Error, uniffi::Error)]
pub enum ErofsError {
    #[error("Invalid EROFS argument: {detail}")]
    InvalidArgument { detail: String },
    #[error("EROFS path not found: {path}")]
    NotFound { path: String },
    #[error("EROFS entry is not a regular file: {path}")]
    NotAFile { path: String },
    #[error("EROFS entry is not a directory: {path}")]
    NotADirectory { path: String },
    #[error("Corrupt or unsupported EROFS archive: {detail}")]
    Corrupt { detail: String },
    #[error("EROFS I/O error (errno={errno}): {detail}")]
    Io { errno: i32, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ErofsEntryType {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ErofsEntryStat {
    pub entry_type: ErofsEntryType,
    pub size: u64,
    pub mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ErofsDirEntry {
    pub name: String,
    pub entry_type: ErofsEntryType,
    pub size: u64,
    pub mode: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct ErofsFileExtent {
    pub offset: u64,
    pub length: u64,
}

struct SliceBacking {
    fd: OwnedFd,
    base_offset: u64,
    length: u64,
}

struct FdSliceImage {
    slice: Arc<SliceBacking>,
}

impl AsyncImage for FdSliceImage {
    async fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> erofs_rs::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(erofs_rs::Error::Overflow("erofs slice offset"))?;
        if end > self.slice.length {
            return Err(erofs_rs::Error::OutOfBounds(format!(
                "read [{offset}..{end}) exceeds EROFS slice length {}",
                self.slice.length
            )));
        }
        let file_offset = self
            .slice
            .base_offset
            .checked_add(offset)
            .ok_or(erofs_rs::Error::Overflow("erofs file offset"))?;
        fd_slice::pread_exact(&self.slice.fd, file_offset, buf).map_err(|err| match err {
            FdReadError::UnexpectedEof { offset, remaining } => erofs_rs::Error::OutOfBounds(
                format!("unexpected EOF at file offset {offset} ({remaining} bytes remaining)"),
            ),
            FdReadError::Os { errno } => erofs_rs::Error::Io(io::Error::from_raw_os_error(errno)),
        })
    }
}

#[derive(uniffi::Object)]
pub struct NativeErofsArchive {
    fs: Arc<AsyncEroFS<FdSliceImage>>,
    slice: Arc<SliceBacking>,
}

#[derive(uniffi::Object)]
pub struct NativeErofsFile {
    fs: Arc<AsyncEroFS<FdSliceImage>>,
    slice: Arc<SliceBacking>,
    inode: Inode,
}

#[uniffi::export]
impl NativeErofsArchive {
    /// Opens a read-only EROFS archive stored inside `[offset .. offset + length)` of `fd`.
    /// Duplicates `fd` immediately with `O_CLOEXEC`.
    #[uniffi::constructor]
    pub fn open_fd_slice(fd: i32, offset: u64, length: u64) -> Result<Arc<Self>, ErofsError> {
        if fd < 0 {
            return Err(ErofsError::InvalidArgument {
                detail: format!("negative fd {fd}"),
            });
        }
        let end = offset
            .checked_add(length)
            .ok_or_else(|| ErofsError::InvalidArgument {
                detail: format!("offset {offset} + length {length} overflows u64"),
            })?;
        if end > i64::MAX as u64 {
            return Err(ErofsError::InvalidArgument {
                detail: format!("slice end {end} exceeds off_t range"),
            });
        }
        let owned_fd = fd_slice::dup_borrowed_fd(fd)
            .map_err(|(errno, detail)| ErofsError::Io { errno, detail })?;
        let slice = Arc::new(SliceBacking {
            fd: owned_fd,
            base_offset: offset,
            length,
        });
        let image = FdSliceImage {
            slice: Arc::clone(&slice),
        };
        let fs = block_on_ready(AsyncEroFS::new(image)).map_err(map_erofs_error)?;
        Ok(Arc::new(Self {
            fs: Arc::new(fs),
            slice,
        }))
    }

    pub fn stat(&self, path: String) -> Result<ErofsEntryStat, ErofsError> {
        let resolved = resolve_path(&self.fs, &path)?;
        Ok(inode_to_stat(&resolved.inode))
    }

    pub fn list_dir(&self, path: String) -> Result<Vec<ErofsDirEntry>, ErofsError> {
        let resolved = resolve_path(&self.fs, &path)?;
        if !resolved.inode.is_dir() {
            return Err(ErofsError::NotADirectory { path });
        }
        let mut walk =
            block_on_ready(self.fs.read_dir(&resolved.canonical)).map_err(map_erofs_error)?;
        let mut entries = Vec::new();
        while let Some(item) = block_on_ready(walk.next_entry()) {
            let entry = item.map_err(map_erofs_error)?;
            let name = String::from_utf8(entry.dir_entry.file_name().to_vec()).map_err(|_| {
                ErofsError::Corrupt {
                    detail: format!("non-UTF-8 entry name under {path}"),
                }
            })?;
            entries.push(ErofsDirEntry {
                name,
                entry_type: entry_type_of(&entry.inode),
                size: entry.inode.data_size(),
                mode: entry.inode.permissions().mode(),
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub fn open_file(&self, path: String) -> Result<Arc<NativeErofsFile>, ErofsError> {
        let inode = resolve_path(&self.fs, &path)?.inode;
        if !inode.is_file() {
            return Err(ErofsError::NotAFile { path });
        }
        Ok(Arc::new(NativeErofsFile {
            fs: Arc::clone(&self.fs),
            slice: Arc::clone(&self.slice),
            inode,
        }))
    }
}

#[uniffi::export]
impl NativeErofsFile {
    pub fn size(&self) -> u64 {
        self.inode.data_size()
    }

    /// Returns the contiguous host-descriptor byte range backing this file when it is stored as
    /// `FLAT_PLAIN` or single-block `FLAT_INLINE` in the primary image. Returned `offset` is
    /// relative to host FD offset 0.
    pub fn flat_extent(&self) -> Option<ErofsFileExtent> {
        if !self.inode.is_file() {
            return None;
        }
        compute_flat_extent(
            &self.slice,
            self.fs.super_block(),
            self.inode.id(),
            self.inode.data_size(),
        )
    }

    /// Reads up to `dst.len()` bytes starting at logical `offset` without mutating file state.
    pub fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<u32, ErofsError> {
        let total = self.inode.data_size();
        if dst.is_empty() || offset >= total {
            return Ok(0);
        }
        let file = self
            .fs
            .open_inode_file(self.inode)
            .map_err(map_erofs_error)?;
        let max_len = usize::try_from(total - offset).unwrap_or(usize::MAX);
        let target = dst.len().min(max_len);
        let mut written = 0usize;
        while written < target {
            let n =
                block_on_ready(file.read_at(&mut dst[written..target], offset + written as u64))
                    .map_err(map_erofs_error)?;
            if n == 0 {
                break;
            }
            written += n;
        }
        u32::try_from(written).map_err(|_| ErofsError::InvalidArgument {
            detail: format!("read_at output length {written} exceeds u32"),
        })
    }

    /// Sequentially writes the full file contents to borrowed writable descriptor `dst_fd`.
    pub fn extract_to_fd(&self, dst_fd: i32) -> Result<u64, ErofsError> {
        if dst_fd < 0 {
            return Err(ErofsError::InvalidArgument {
                detail: format!("negative dst_fd {dst_fd}"),
            });
        }
        let mut file = self
            .fs
            .open_inode_file(self.inode)
            .map_err(map_erofs_error)?;
        let mut buf = vec![0u8; EXTRACT_CHUNK_BYTES];
        let mut total_written = 0u64;
        loop {
            let n = block_on_ready(file.read(&mut buf)).map_err(map_erofs_error)?;
            if n == 0 {
                break;
            }
            fd_slice::write_all_borrowed_fd(dst_fd, &buf[..n])
                .map_err(|(errno, detail)| ErofsError::Io { errno, detail })?;
            total_written += n as u64;
        }
        Ok(total_written)
    }
}

struct ResolvedPath {
    canonical: String,
    inode: Inode,
}

fn resolve_path(fs: &AsyncEroFS<FdSliceImage>, raw_path: &str) -> Result<ResolvedPath, ErofsError> {
    if raw_path.contains('\0') {
        return Err(ErofsError::InvalidArgument {
            detail: format!("path contains NUL byte: {raw_path:?}"),
        });
    }
    let mut must_be_dir = raw_path.ends_with('/');
    let initial = normalize_components(raw_path)?;
    let mut pending: Vec<String> = initial.into_iter().rev().collect();
    let root_inode =
        block_on_ready(fs.get_inode(fs.super_block().root_inode_id())).map_err(map_erofs_error)?;
    let mut resolved: Vec<(String, Inode)> = Vec::new();
    let mut current = root_inode;
    let mut symlinks_followed = 0usize;

    while let Some(part) = pending.pop() {
        if !current.is_dir() {
            return Err(ErofsError::NotADirectory {
                path: format_canonical(&resolved),
            });
        }
        if part == "." {
            continue;
        }
        if part == ".." {
            if resolved.pop().is_some() {
                current = resolved.last().map_or(root_inode, |(_, inode)| *inode);
            }
            continue;
        }
        let parent_path = format_canonical(&resolved);
        let child =
            find_child_inode(fs, &parent_path, &part)?.ok_or_else(|| ErofsError::NotFound {
                path: raw_path.to_owned(),
            })?;
        if child.is_symlink() {
            symlinks_followed += 1;
            if symlinks_followed > MAX_SYMLINK_DEPTH {
                return Err(ErofsError::Corrupt {
                    detail: format!("symlink loop resolving {raw_path}"),
                });
            }
            let target = block_on_ready(fs.read_link_inode(child)).map_err(map_erofs_error)?;
            let target_str =
                String::from_utf8(target.as_bytes().to_vec()).map_err(|_| ErofsError::Corrupt {
                    detail: format!("non-UTF-8 symlink target resolving {raw_path}"),
                })?;
            if target_str.ends_with('/') {
                if pending.is_empty() {
                    must_be_dir = true;
                } else {
                    pending.push(".".to_owned());
                }
            }
            if target_str.starts_with('/') {
                resolved.clear();
                current = root_inode;
            }
            for seg in normalize_components(&target_str)?.into_iter().rev() {
                pending.push(seg);
            }
            continue;
        }
        resolved.push((part, child));
        current = child;
    }

    if must_be_dir && !current.is_dir() {
        return Err(ErofsError::NotADirectory {
            path: raw_path.to_owned(),
        });
    }
    Ok(ResolvedPath {
        canonical: format_canonical(&resolved),
        inode: current,
    })
}

fn find_child_inode(
    fs: &AsyncEroFS<FdSliceImage>,
    parent_canonical: &str,
    name: &str,
) -> Result<Option<Inode>, ErofsError> {
    let mut walk = block_on_ready(fs.read_dir(parent_canonical)).map_err(map_erofs_error)?;
    while let Some(item) = block_on_ready(walk.next_entry()) {
        let entry = item.map_err(map_erofs_error)?;
        if entry.dir_entry.file_name() == name.as_bytes() {
            return Ok(Some(entry.inode));
        }
    }
    Ok(None)
}

fn normalize_components(raw_path: &str) -> Result<Vec<String>, ErofsError> {
    let mut parts = Vec::new();
    for seg in raw_path.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg.contains('\0') {
            return Err(ErofsError::InvalidArgument {
                detail: format!("invalid path component: {seg:?}"),
            });
        }
        parts.push(seg.to_owned());
    }
    Ok(parts)
}

fn format_canonical(parts: &[(String, Inode)]) -> String {
    if parts.is_empty() {
        "/".to_owned()
    } else {
        let mut out = String::new();
        for (part, _) in parts {
            out.push('/');
            out.push_str(part);
        }
        out
    }
}

fn entry_type_of(inode: &Inode) -> ErofsEntryType {
    if inode.is_file() {
        ErofsEntryType::File
    } else if inode.is_dir() {
        ErofsEntryType::Directory
    } else if inode.is_symlink() {
        ErofsEntryType::Symlink
    } else {
        ErofsEntryType::Other
    }
}

fn inode_to_stat(inode: &Inode) -> ErofsEntryStat {
    ErofsEntryStat {
        entry_type: entry_type_of(inode),
        size: inode.data_size(),
        mode: inode.permissions().mode(),
    }
}

fn block_on_ready<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => unreachable!("FdSliceImage::read_exact_at never yields Pending"),
    }
}

fn compute_flat_extent(
    slice: &SliceBacking,
    sb: &SuperBlock,
    nid: u64,
    size: u64,
) -> Option<ErofsFileExtent> {
    if size == 0 {
        return None;
    }
    if nid & NID_METABOX != 0 {
        return None;
    }
    if sb.feature_incompat & FEATURE_INCOMPAT_48BIT != 0 {
        return None;
    }
    if sb.feature_incompat & FEATURE_INCOMPAT_DEVICE_TABLE != 0 && sb.extra_devices != 0 {
        return None;
    }
    let blkszbits = u32::from(sb.blk_size_bits);
    let block_size = 1u64.checked_shl(blkszbits)?;
    let meta_base = u64::from(sb.meta_blk_addr).checked_shl(blkszbits)?;
    let inode_off = meta_base.checked_add(nid.checked_mul(INODE_COMPACT_SIZE)?)?;
    if inode_off.checked_add(INODE_COMPACT_SIZE)? > slice.length {
        return None;
    }

    let mut raw = [0u8; INODE_COMPACT_SIZE as usize];
    let inode_file_off = slice.base_offset.checked_add(inode_off)?;
    fd_slice::pread_exact(&slice.fd, inode_file_off, &mut raw).ok()?;

    let format = u16::from_le_bytes([raw[0], raw[1]]);
    let xattr_count = u16::from_le_bytes([raw[2], raw[3]]);
    let is_extended = format & INODE_FMT_EXTENDED != 0;
    if !is_extended && format & INODE_FMT_NLINK_1_WIDE != 0 {
        return None;
    }
    let inode_size = if is_extended {
        INODE_EXTENDED_SIZE
    } else {
        INODE_COMPACT_SIZE
    };
    if inode_off.checked_add(inode_size)? > slice.length {
        return None;
    }
    let raw_blkaddr = u32::from_le_bytes([
        raw[INODE_RAW_BLKADDR_OFFSET],
        raw[INODE_RAW_BLKADDR_OFFSET + 1],
        raw[INODE_RAW_BLKADDR_OFFSET + 2],
        raw[INODE_RAW_BLKADDR_OFFSET + 3],
    ]);
    let layout = (format & INODE_FMT_LAYOUT_MASK) >> 1;
    let rel_offset = match layout {
        LAYOUT_FLAT_PLAIN => {
            if raw_blkaddr == u32::MAX {
                return None;
            }
            u64::from(raw_blkaddr).checked_mul(block_size)?
        }
        LAYOUT_FLAT_INLINE => {
            if size >= block_size {
                return None;
            }
            let xattr_size = if xattr_count == 0 {
                0
            } else {
                XATTR_HEADER_SIZE + u64::from(xattr_count - 1) * XATTR_ENTRY_SIZE
            };
            let inline_off = inode_off.checked_add(inode_size)?.checked_add(xattr_size)?;
            if (inline_off % block_size).checked_add(size)? > block_size {
                return None;
            }
            inline_off
        }
        _ => return None,
    };
    if rel_offset.checked_add(size)? > slice.length {
        return None;
    }
    let offset = slice.base_offset.checked_add(rel_offset)?;
    if offset.checked_add(size)? > i64::MAX as u64 {
        return None;
    }
    Some(ErofsFileExtent {
        offset,
        length: size,
    })
}

fn map_erofs_error(err: erofs_rs::Error) -> ErofsError {
    match err {
        erofs_rs::Error::PathNotFound(path) => ErofsError::NotFound { path },
        erofs_rs::Error::NotAFile(path) => ErofsError::NotAFile { path },
        erofs_rs::Error::NotADirectory(path) => ErofsError::NotADirectory { path },
        erofs_rs::Error::Io(io_err) => ErofsError::Io {
            errno: io_err.raw_os_error().unwrap_or(libc::EIO),
            detail: io_err.to_string(),
        },
        other => ErofsError::Corrupt {
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests;
