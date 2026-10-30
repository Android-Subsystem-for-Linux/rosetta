//! 追加发布的双映射代码区；Mapping 随最后一个 Arena/Executable 释放。
use super::{Executable, asm};
use crate::{backend::Artifact, target::A64Features};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr::NonNull,
    sync::{Arc, OnceLock},
};

pub(super) struct Mapping {
    pub(super) write: NonNull<libc::c_void>,
    pub(super) execute: NonNull<libc::c_void>,
    pub(super) bytes: usize,
}

// 写视图只由唯一 Arena 在 &mut self 下追加访问，执行者只能观察已发布
// 区间；已发布字节不再修改。Arc 保持两份映射活到最后一个执行者退出。
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

/// 有界、追加发布的双映射代码区；一个代码区服务多份产物。满额返回
/// `OutOfMemory`，由所有者决定是否整体回收（见 `rewind`）。
pub struct Arena {
    mapping: Arc<Mapping>,
    used: usize,
}

impl Arena {
    pub(super) fn host_features() -> A64Features {
        static FEATURES: OnceLock<A64Features> = OnceLock::new();
        *FEATURES.get_or_init(|| {
            // 系统 HWCAP 跨核有效，不采用 target-feature=+dit 的编译期假设。
            let hwcap = unsafe { libc::getauxval(libc::AT_HWCAP) };
            A64Features::new(
                hwcap & libc::HWCAP_DIT != 0,
                hwcap & libc::HWCAP_ATOMICS != 0,
            )
            .with_crypto(hwcap & libc::HWCAP_AES != 0, hwcap & libc::HWCAP_PMULL != 0)
            .with_crc(hwcap & libc::HWCAP_CRC32 != 0)
        })
    }

    pub fn new(budget: usize) -> io::Result<Self> {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size =
            usize::try_from(page_size).map_err(|_| io::Error::other("invalid page size"))?;
        if page_size == 0 || budget < page_size || !budget.is_multiple_of(page_size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "code budget must be a positive whole number of host pages",
            ));
        }
        // API26 的 bionic 未提供 memfd_create 符号；直接使用 Linux 系统调用。
        let raw = unsafe {
            libc::syscall(
                libc::SYS_memfd_create,
                c"shim-code".as_ptr(),
                libc::MFD_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
        let size = libc::off_t::try_from(budget)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "code budget overflow"))?;
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let write = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                budget,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if write == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let execute = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                budget,
                libc::PROT_READ | libc::PROT_EXEC,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if execute == libc::MAP_FAILED {
            let error = io::Error::last_os_error();
            unsafe {
                libc::munmap(write, budget);
            }
            return Err(error);
        }
        Ok(Self {
            mapping: Arc::new(Mapping {
                write: NonNull::new(write).expect("mmap write address"),
                execute: NonNull::new(execute).expect("mmap execute address"),
                bytes: budget,
            }),
            used: 0,
        })
    }

    pub fn remaining(&self) -> usize {
        self.mapping.bytes - self.used
    }

    /// 已发布字节的末尾，供所有者记录回收点。
    pub(super) fn used(&self) -> usize {
        self.used
    }

    /// 把分配点退回 `mark`，此后的空间被新产物覆盖。
    ///
    /// # Safety
    /// 在 `mark` 之后发布的 Executable 不得再被执行或读取机器码：调用方
    /// 已撤销它们的全部入口与索引，且没有执行者处在原生代码中。仍存活的
    /// Executable 句柄只保持映射，不得再交给执行线程。
    pub(super) unsafe fn rewind(&mut self, mark: usize) {
        assert!(mark <= self.used, "rewind beyond the published end");
        self.used = mark;
    }

    pub fn publish(&mut self, artifact: Arc<Artifact>) -> io::Result<Executable> {
        // Executable 的唯一构造口。条件、系统 HWCAP 和发布后的产物均不变，
        // 因而无需在每次 run 或每条 guest 指令里重复校验。
        artifact
            .target()
            .validate_host(Self::host_features())
            .map_err(|error| io::Error::new(io::ErrorKind::Unsupported, error))?;
        let length = artifact.code().len();
        let consumed = length
            .checked_add(15)
            .map(|n| n & !15)
            .ok_or_else(|| io::Error::other("code size overflow"))?;
        if consumed > self.remaining() {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "code arena exhausted",
            ));
        }
        let offset = self.used;
        let write = unsafe { self.mapping.write.as_ptr().cast::<u8>().add(offset) };
        let execute = unsafe { self.mapping.execute.as_ptr().cast::<u8>().add(offset) };
        // 已发布区间永不重写；只持有映射的私有写视图，不对外暴露写指针。
        unsafe {
            std::ptr::copy_nonoverlapping(artifact.code().as_ptr(), write, length);
            asm::publish(write, execute, length);
        }
        self.used += consumed;
        Ok(Executable::new(artifact, Arc::clone(&self.mapping), offset))
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.write.as_ptr(), self.bytes);
            libc::munmap(self.execute.as_ptr(), self.bytes);
        }
    }
}
