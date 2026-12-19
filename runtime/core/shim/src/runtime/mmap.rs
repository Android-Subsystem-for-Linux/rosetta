//! 进程内匿名与共享文件 `mmap` RAII 封装：集中管理 `rustix::mm` 映射、回收与解除映射。
use rustix::mm::{Advice, MapFlags, ProtFlags, madvise, mmap, mmap_anonymous, munmap};
use std::{
    ffi::c_void,
    io,
    os::fd::AsFd,
    ptr::{self, NonNull},
};

/// 独占一份由 `mmap` 分配的虚拟地址区间，析构时自动 `munmap`，不对外构造 Rust 字节引用。
pub(in crate::runtime) struct Mapping {
    ptr: NonNull<c_void>,
    len: usize,
}

// SAFETY: `Mapping` 独占内核 VMA 所有权，内部无线程局部状态；调用方负责跨线程内存同步。
unsafe impl Send for Mapping {}
// SAFETY: 同上；仅暴露裸指针地址与长度，不生成可变字节引用。
unsafe impl Sync for Mapping {}

impl Mapping {
    /// 申请匿名私有延迟提交（`MAP_PRIVATE | MAP_NORESERVE`）映射。
    pub(in crate::runtime) fn anonymous(len: usize, prot: ProtFlags) -> io::Result<Self> {
        // SAFETY: 地址传 null 由内核选择不重叠的新匿名私有映射。
        let raw = unsafe {
            mmap_anonymous(
                ptr::null_mut(),
                len,
                prot,
                MapFlags::PRIVATE | MapFlags::NORESERVE,
            )
        }?;
        let ptr = NonNull::new(raw).ok_or_else(|| io::Error::other("mmap returned null"))?;
        Ok(Self { ptr, len })
    }

    /// 申请起点按 `align`（2 的幂，不小于宿主页）对齐的匿名私有映射。
    pub(in crate::runtime) fn anonymous_aligned(
        len: usize,
        align: usize,
        prot: ProtFlags,
    ) -> io::Result<Self> {
        let total = len
            .checked_add(align)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let raw = Self::anonymous(total, prot)?;
        let start = raw.ptr.as_ptr().addr();
        let head = start.next_multiple_of(align) - start;
        let tail = align - head;
        let base = raw.ptr.as_ptr().cast::<u8>();
        // 交由下方手动按需修剪首尾后重建唯一 Mapping。
        std::mem::forget(raw);
        // SAFETY: `head` 与 `tail` 均落在刚建立的 `total` 字节映射首尾，修剪后不再访问。
        unsafe {
            if head != 0 {
                let _ = munmap(base.cast(), head);
            }
            if tail != 0 {
                let _ = munmap(base.add(head + len).cast(), tail);
            }
            Ok(Self {
                ptr: NonNull::new_unchecked(base.add(head).cast()),
                len,
            })
        }
    }

    /// 映射文件描述符的 `MAP_SHARED` 视图。
    ///
    /// # Safety
    /// 调用方须保证 `fd` 在 `offset..offset + len` 内有合法可访问的后备字节，且并发访问遵守共享内存同步契约。
    pub(in crate::runtime) unsafe fn shared_file<Fd: AsFd>(
        fd: Fd,
        len: usize,
        prot: ProtFlags,
        offset: u64,
    ) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "zero-length mmap",
            ));
        }
        // SAFETY: 遵循调用方的后备文件前提；null 地址由内核分配独立虚拟区间。
        let raw = unsafe { mmap(ptr::null_mut(), len, prot, MapFlags::SHARED, fd, offset) }?;
        let ptr = NonNull::new(raw).ok_or_else(|| io::Error::other("mmap returned null"))?;
        Ok(Self { ptr, len })
    }

    pub(in crate::runtime) fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }

    pub(in crate::runtime) fn as_u8_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr().cast::<u8>()
    }

    pub(in crate::runtime) fn len(&self) -> usize {
        self.len
    }

    /// 对 `[offset .. offset + len)` 发出 Linux `MADV_DONTNEED`（丢弃匿名私有页并按需重新清零）。
    ///
    /// # Safety
    /// 调用方须保证无并发读者依赖该区间原有内容，且区间在映射内并按宿主页对齐。
    pub(in crate::runtime) unsafe fn dontneed(&self, offset: usize, len: usize) -> io::Result<()> {
        if len == 0 {
            return Ok(());
        }
        debug_assert!(offset.checked_add(len).is_some_and(|end| end <= self.len));
        // SAFETY: 区间位于本映射内；Android/Linux 必须用 `Advice::LinuxDontNeed`（`MADV_DONTNEED`）。
        unsafe {
            madvise(
                self.ptr.as_ptr().cast::<u8>().add(offset).cast(),
                len,
                Advice::LinuxDontNeed,
            )?;
        }
        Ok(())
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` 与 `self.len` 来自本类型匹配的 `mmap`，析构只执行一次。
        let _ = unsafe { munmap(self.ptr.as_ptr(), self.len) };
    }
}
