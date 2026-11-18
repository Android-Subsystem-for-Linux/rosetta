//! 唯一拥有地址预留；子区间只用 MAP_FIXED 替换，不主动解除预留形成洞。

use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

mod error;
mod recovery;
pub use error::FixedError;

/// 由调用方明确指定容量的宿主地址区间，两端各保留一个真实宿主页的保护带。
/// 不产生 Rust 内存引用；访问其中的字节仍由原生执行者承担同步及有效性责任。
pub struct Reservation {
    mapping: *mut libc::c_void,
    capacity: usize,
    page_size: usize,
}

// 映射归本对象唯一所有，移动不改变地址。所有映射更新要求 &mut self；
// 共享引用只读取地址与尺寸，既不产生字节引用，也不提供内存读写操作。
unsafe impl Send for Reservation {}
unsafe impl Sync for Reservation {}

impl Reservation {
    pub fn new(capacity: usize) -> io::Result<Self> {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size < 0 {
            return Err(io::Error::last_os_error());
        }
        let page_size = usize::try_from(page_size)
            .ok()
            .filter(|size| *size != 0)
            .ok_or_else(|| io::Error::other("invalid host page size"))?;
        if capacity == 0 || !capacity.is_multiple_of(page_size) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let total = capacity
            .checked_add(page_size)
            .and_then(|size| size.checked_add(page_size))
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let mapping = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                total,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if mapping == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            mapping,
            capacity,
            page_size,
        })
    }

    pub fn base(&self) -> u64 {
        // 成功的 mmap 保证整个 total 地址区间有效；不使用要求 isize 长度的 ptr.add。
        (self.mapping.addr() + self.page_size) as u64
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    fn address(&self, offset: usize, length: usize) -> io::Result<*mut libc::c_void> {
        if length == 0
            || !offset.is_multiple_of(self.page_size)
            || !length.is_multiple_of(self.page_size)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let end = offset
            .checked_add(length)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        if end > self.capacity {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        Ok((self.base() as usize + offset) as *mut libc::c_void)
    }

    /// 按原生参数替换预留内部的整页范围；文件描述符只借用到 mmap 返回。
    /// 拒绝 NOREPLACE、自动增长及显式大页，避免越出所有权范围。非匿名文件
    /// hugetlbfs 的 inode 块大小等于该挂载的大页大小，内核可能按它扩大映射长度。
    /// 原生失败原样返回，不承诺失败原子性、回滚或旧映射仍可访问。
    ///
    /// # Safety
    /// 调用方负责与执行者及内存读者同步，不能使仍存活的 Rust 引用或协议
    /// 视图失效。MAP_FIXED 失败可能已解除旧映射，使其他宿主分配者占用
    /// 空洞；返回后不能无条件重试或 Drop。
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
        let address = self
            .address(offset, length)
            .map_err(FixedError::BeforeUpdate)?;
        if flags & libc::MAP_FIXED == 0
            || flags & linux_raw_sys::general::MAP_FIXED_NOREPLACE as i32 != 0
            || flags & libc::MAP_GROWSDOWN != 0
            || flags & libc::MAP_HUGETLB != 0
            || !file_offset.is_multiple_of(self.page_size as u64)
        {
            return Err(FixedError::BeforeUpdate(io::Error::from_raw_os_error(
                libc::EINVAL,
            )));
        }
        let native_offset = libc::off_t::try_from(file_offset)
            .map_err(|_| FixedError::BeforeUpdate(io::Error::from_raw_os_error(libc::EOVERFLOW)))?;
        if flags & libc::MAP_ANONYMOUS == 0
            && let Some(file) = file
            // hugetlbfs sets s_blocksize_bits to huge_page_shift. Ordinary
            // page-sized files, including AppFuse, need no filesystem stat.
            && rustix::fs::fstat(file)
                .map_err(|error| FixedError::BeforeUpdate(error.into()))?
                .st_blksize as u64 > self.page_size as u64
            && rustix::fs::fstatfs(file)
                .map_err(|error| FixedError::BeforeUpdate(error.into()))?
                .f_type as u64
                == u64::from(linux_raw_sys::general::HUGETLBFS_MAGIC)
        {
            return Err(FixedError::BeforeUpdate(io::Error::from_raw_os_error(
                libc::EINVAL,
            )));
        }
        let result = unsafe {
            libc::mmap(
                address,
                length,
                protection,
                flags,
                file.map_or(-1, |file| file.as_raw_fd()),
                native_offset,
            )
        };
        if result == libc::MAP_FAILED {
            return Err(FixedError::NativeUpdate(io::Error::last_os_error()));
        }
        Ok(())
    }

    /// 原生 mprotect；失败可能只完成部分范围，不承诺回滚。
    pub fn protect(&mut self, offset: usize, length: usize, protection: i32) -> io::Result<()> {
        let address = self.address(offset, length)?;
        if unsafe { libc::mprotect(address, length, protection) } != 0 {
            return Err(io::Error::last_os_error());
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

impl Drop for Reservation {
    fn drop(&mut self) {
        // total 在构造时已检查溢出；保护带和中间的全部子映射一起释放。
        unsafe {
            libc::munmap(self.mapping, self.capacity + self.page_size * 2);
        }
    }
}

#[cfg(test)]
mod tests;
