//! `SHC3` 持久缓存的共享 `mmap` 视图封装：集中隔离全部 `unsafe` 映射与原子布局访问。
//!
//! 所有跨进程共享可变字段均通过 `AtomicU64` 访问，数据文件严格只追加且仅在核对
//! `TableHeader::data_tail` 后构造只读字节切片，杜绝别名 UB 与越界 `SIGBUS`。

use std::{
    fs::File,
    io,
    os::fd::AsRawFd,
    ptr::{self, NonNull},
    slice,
    sync::atomic::AtomicU64,
};

pub(super) const META_FILE_BYTES: usize = 4096;
pub(super) const TABLE_HEADER_BYTES: usize = 64;
pub(super) const TABLE_SLOT_BYTES: usize = 32;

#[repr(C, align(64))]
pub(super) struct MetaPage {
    pub magic: AtomicU64,
    pub epoch: AtomicU64,
    pub current_gen: AtomicU64,
    pub previous_gen: AtomicU64,
    _pad: [u64; 4],
}

#[repr(C, align(64))]
pub(super) struct TableHeader {
    pub magic: AtomicU64,
    pub data_tail: AtomicU64,
    pub count: AtomicU64,
    pub slot_mask: AtomicU64,
    _pad: [u64; 4],
}

#[repr(C)]
pub(super) struct TableSlot {
    /// 非零即已发布（Release/Acquire 同步锚点）；精确键低 64 位（为 0 时折为 1）。
    pub key_lo: AtomicU64,
    /// 精确键高 64 位。
    pub key_hi: AtomicU64,
    /// 预扫描 64 位前缀快速键（非 0）。
    pub fast_key: AtomicU64,
    /// 低 32 位为 `offset / 8`（覆盖 32 GiB），高 32 位为 `payload_len`。
    pub loc: AtomicU64,
}

const _: () = assert!(size_of::<MetaPage>() == 64);
const _: () = assert!(size_of::<MetaPage>() <= META_FILE_BYTES);
const _: () = assert!(size_of::<TableHeader>() == TABLE_HEADER_BYTES);
const _: () = assert!(size_of::<TableSlot>() == TABLE_SLOT_BYTES);

struct Mmap {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: 共享映射由内核页缓存支撑，全部可变访问经 `AtomicU64` 完成，
// 数据区已发布字节只读不可变，可安全跨线程共享。
unsafe impl Send for Mmap {}
// SAFETY: 同上。
unsafe impl Sync for Mmap {}

impl Mmap {
    fn map(file: &File, len: usize, writable: bool) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "zero-length mmap",
            ));
        }
        let prot = if writable {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        // SAFETY: `file` 为活文件描述符，`len > 0`，`MAP_SHARED` 由内核分配独立虚拟区间。
        let raw = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                prot,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(raw.cast::<u8>())
            .ok_or_else(|| io::Error::other("mmap returned null pointer"))?;
        Ok(Self { ptr, len })
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 与 `self.len` 来自匹配的 `libc::mmap` 成功调用，且 `Drop` 仅执行一次。
        unsafe {
            let _ = libc::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}

pub(super) struct MetaView {
    mmap: Mmap,
}

impl MetaView {
    pub(super) fn map(file: &File, writable: bool) -> io::Result<Self> {
        let len = file.metadata()?.len();
        if len < META_FILE_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("meta file shorter than {META_FILE_BYTES} bytes ({len})"),
            ));
        }
        let mmap = Mmap::map(file, META_FILE_BYTES, writable)?;
        assert!(mmap.ptr.as_ptr().cast::<MetaPage>().is_aligned());
        Ok(Self { mmap })
    }

    pub(super) fn page(&self) -> &MetaPage {
        // SAFETY: `mmap` 长度至少为 `META_FILE_BYTES >= size_of::<MetaPage>()` 且页对齐，
        // `MetaPage` 全部字段为 `AtomicU64`，允许并发共享访问。
        unsafe { &*self.mmap.ptr.as_ptr().cast::<MetaPage>() }
    }
}

pub(super) struct TableView {
    mmap: Mmap,
    slot_count: usize,
}

impl TableView {
    pub(super) fn required_bytes(slot_count: usize) -> io::Result<usize> {
        slot_count
            .checked_mul(TABLE_SLOT_BYTES)
            .and_then(|bytes| bytes.checked_add(TABLE_HEADER_BYTES))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "table size overflow"))
    }

    pub(super) fn map(file: &File, slot_count: usize, writable: bool) -> io::Result<Self> {
        if slot_count == 0 || !slot_count.is_power_of_two() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid table slot count {slot_count}"),
            ));
        }
        let bytes = Self::required_bytes(slot_count)?;
        let actual = file.metadata()?.len();
        if actual < bytes as u64 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("table file shorter than {bytes} bytes ({actual})"),
            ));
        }
        let mmap = Mmap::map(file, bytes, writable)?;
        assert!(mmap.ptr.as_ptr().cast::<TableHeader>().is_aligned());
        Ok(Self { mmap, slot_count })
    }

    pub(super) fn header(&self) -> &TableHeader {
        // SAFETY: 映射长度 >= `TABLE_HEADER_BYTES` 且页对齐，字段全为 `AtomicU64`。
        unsafe { &*self.mmap.ptr.as_ptr().cast::<TableHeader>() }
    }

    pub(super) fn slots(&self) -> &[TableSlot] {
        // SAFETY: 映射长度为 `TABLE_HEADER_BYTES + self.slot_count * TABLE_SLOT_BYTES`，
        // 偏移 64 满足 `TableSlot` 8 字节对齐，字段全为 `AtomicU64`。
        unsafe {
            let base = self
                .mmap
                .ptr
                .as_ptr()
                .add(TABLE_HEADER_BYTES)
                .cast::<TableSlot>();
            slice::from_raw_parts(base, self.slot_count)
        }
    }
}

pub(super) struct DataView {
    mmap: Mmap,
}

impl DataView {
    pub(super) fn map_readonly(file: &File, capacity: usize) -> io::Result<Self> {
        Ok(Self {
            mmap: Mmap::map(file, capacity, false)?,
        })
    }

    pub(super) fn capacity(&self) -> usize {
        self.mmap.len
    }

    /// 返回 `[offset .. offset + len)` 的只读切片，前提是已发布尾部 `published_tail` 与
    /// 映射容量均完整覆盖该区间。
    pub(super) fn slice(&self, offset: usize, len: usize, published_tail: u64) -> Option<&[u8]> {
        let end = offset.checked_add(len)?;
        let tail = usize::try_from(published_tail).ok()?;
        if end > tail || end > self.mmap.len {
            return None;
        }
        // SAFETY: `end <= tail` 保证写者已在 `data_tail.store(..., Release)` 前完成
        // `write_all_at` 落盘，且数据文件严格只追加，已发布区间内容不可变。
        Some(unsafe { slice::from_raw_parts(self.mmap.ptr.as_ptr().add(offset), len) })
    }
}
