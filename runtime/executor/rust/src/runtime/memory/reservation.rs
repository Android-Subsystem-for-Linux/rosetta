//! 唯一拥有地址预留；子区间只用 MAP_FIXED 替换，不主动解除预留形成洞。

use crate::runtime::mmap::Mapping;
use rustix::mm::{MprotectFlags, ProtFlags, mprotect};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

mod recovery;

/// 固定映射失败所处的阶段；错误码本身不能证明映射仍归调用方所有。
#[derive(Debug, thiserror::Error)]
pub enum FixedError {
    /// 原生 MAP_FIXED 尚未调用；原映射不变。
    #[error("fixed mapping rejected before update: {0}")]
    BeforeUpdate(#[source] io::Error),
    /// 原生 MAP_FIXED 已调用并失败；旧映射或地址所有权可能已经丢失。
    #[error("native fixed mapping update failed: {0}")]
    NativeUpdate(#[source] io::Error),
}

/// 由调用方明确指定容量的宿主地址区间，两端保留 `PROT_NONE` 保护带（默认各一个真实宿主页）。
/// 不产生 Rust 内存引用；访问其中的字节仍由原生执行者承担同步及有效性责任。
/// 所有偏移与长度由调用方保证为预留内的整页区间。
pub struct Reservation {
    mapping: Mapping,
    capacity: usize,
    page_size: usize,
    lower_guard: usize,
}

impl Reservation {
    /// `capacity` 是宿主页的整数倍，两端各保留一个真实宿主页的 `PROT_NONE` 保护带。
    pub fn new(capacity: usize) -> io::Result<Self> {
        let page_size = rustix::param::page_size();
        Self::new_guarded(capacity, page_size, page_size)
    }

    /// `capacity`、`lower_guard` 与 `upper_guard` 均为真实宿主页的非零整数倍；
    /// 用于大窗口在 `window_base` 下方/上方建立宽 `PROT_NONE` 保护带（单 VMA、零 RSS），
    /// 防止直接模式负偏移或越界访存穿透到邻近宿主映射。
    pub fn new_guarded(
        capacity: usize,
        lower_guard: usize,
        upper_guard: usize,
    ) -> io::Result<Self> {
        let page_size = rustix::param::page_size();
        if lower_guard == 0
            || upper_guard == 0
            || !lower_guard.is_multiple_of(page_size)
            || !upper_guard.is_multiple_of(page_size)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let total = capacity
            .checked_add(lower_guard)
            .and_then(|value| value.checked_add(upper_guard))
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let mapping = Mapping::anonymous(total, ProtFlags::empty())?;
        Ok(Self {
            mapping,
            capacity,
            page_size,
            lower_guard,
        })
    }

    pub fn base(&self) -> u64 {
        // 成功的 mmap 保证整个 total 地址区间有效；不使用要求 isize 长度的 ptr.add。
        (self.mapping.as_ptr().addr() + self.lower_guard) as u64
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    fn address(&self, offset: usize) -> *mut libc::c_void {
        (self.base() as usize + offset) as *mut libc::c_void
    }

    /// 按原生参数替换预留内部的整页范围；文件描述符只借用到 mmap 返回。
    /// 非匿名文件映射先在调用 MAP_FIXED 前拒绝 hugetlbfs：其 inode 块大小
    /// 等于该挂载的大页大小，内核可能按它扩大映射长度，越过保护带。
    /// 不承诺原生失败的原子性、回滚或旧映射仍可访问。
    ///
    /// # Safety
    /// 调用方负责与执行者及内存读者同步，不能使仍存活的 Rust 引用或协议
    /// 视图失效。`flags` 含 MAP_FIXED。MAP_FIXED 失败可能已解除旧映射，
    /// 使其他宿主分配者占用空洞；返回后不能无条件重试或 Drop。
    /// 若无法在排他的地址空间操作环境中证明并恢复完整所有权，调用方必须
    /// 放弃本对象（例如 mem::forget）且不再使用其地址，或直接结束原生进程。
    /// BeforeUpdate 表示尚未调用 MAP_FIXED；NativeUpdate 表示已调用并失败，
    /// 不能仅凭 errno 推断失败阶段或所有权。
    pub unsafe fn replace(
        &mut self,
        offset: usize,
        length: usize,
        protection: i32,
        flags: i32,
        file: Option<BorrowedFd<'_>>,
        file_offset: u64,
    ) -> Result<(), FixedError> {
        let before_update = |error: io::Error| FixedError::BeforeUpdate(error);
        if flags & libc::MAP_ANONYMOUS == 0
            && let Some(file) = file
            // hugetlbfs sets s_blocksize_bits to huge_page_shift. Ordinary
            // page-sized files (including APK-backed EROFS slices) need no
            // filesystem stat.
            && rustix::fs::fstat(file)
                .map_err(|error| before_update(error.into()))?
                .st_blksize as u64
                > self.page_size as u64
            && rustix::fs::fstatfs(file)
                .map_err(|error| before_update(error.into()))?
                .f_type as u64
                == u64::from(linux_raw_sys::general::HUGETLBFS_MAGIC)
        {
            return Err(before_update(io::Error::from_raw_os_error(libc::EINVAL)));
        }
        // SAFETY: the caller keeps the range inside this reservation and
        // synchronizes every reader of the replaced pages.
        let result = unsafe {
            libc::mmap(
                self.address(offset),
                length,
                protection,
                flags,
                file.map_or(-1, |file| file.as_raw_fd()),
                file_offset as libc::off_t,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(FixedError::NativeUpdate(io::Error::last_os_error()));
        }
        Ok(())
    }

    /// 原生 mprotect；失败可能只完成部分范围，不承诺回滚。
    pub fn protect(&mut self, offset: usize, length: usize, protection: i32) -> io::Result<()> {
        // 安全函数不能改动预留以外的页。
        if offset
            .checked_add(length)
            .is_none_or(|end| end > self.capacity)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        // SAFETY: the range lies inside this reservation and changing its
        // protection creates no Rust reference.
        unsafe {
            mprotect(
                self.address(offset),
                length,
                MprotectFlags::from_bits_retain(protection as u32),
            )?;
        }
        Ok(())
    }

    /// 恢复无访问权限的匿名预留；成功后原文件映射及脏页已被替换。
    ///
    /// # Safety
    /// 与 [`Self::replace`] 相同；匿名 MAP_FIXED 失败也不能假定预留仍完整。
    pub unsafe fn reset(&mut self, offset: usize, length: usize) -> Result<(), FixedError> {
        unsafe {
            self.replace(
                offset,
                length,
                libc::PROT_NONE,
                libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                None,
                0,
            )
        }
    }
}

#[cfg(test)]
mod tests;
