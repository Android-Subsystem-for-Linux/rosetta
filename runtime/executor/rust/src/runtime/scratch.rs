//! 每执行线程私有的 16 KiB 双映射单步暂存代码页（`SingleStepScratch`）：
//! 供 16 KiB 宿主 Mixed 页单步（`SoftMmuMode::SingleStep`）使用，零 Arena 分配、零 JumpTables 登记、
//! 零 `Code` 锁争用与零 `Code.retired` 增长。4 KiB 宿主惰性不创建。
use super::{Arena, asm, mmap::Mapping as MmapRegion};
use crate::{
    backend::{Artifact, RecoveryTable},
    recovery::RecoveryError,
    source::Isa,
    target::Target,
};
use rustix::{
    fs::{MemfdFlags, ftruncate, memfd_create},
    mm::ProtFlags,
};
use std::{io, os::fd::OwnedFd};

/// 发布在线程私有暂存页上的单步产物元数据；生命周期受限于本次单步执行。
pub(in crate::runtime) struct ScratchExecutable {
    entry: u64,
    isa: Isa,
    target: Target,
    execute_base: u64,
    code_len: u32,
    recovery: Box<[u8]>,
    atomic_resumes: Box<[(u64, u32)]>,
}

impl ScratchExecutable {
    #[inline]
    pub(in crate::runtime) fn entry(&self) -> u64 {
        self.entry
    }

    #[inline]
    pub(in crate::runtime) fn isa(&self) -> Isa {
        self.isa
    }

    #[inline]
    pub(in crate::runtime) fn target(&self) -> Target {
        self.target
    }

    #[inline]
    pub(in crate::runtime) fn code_address(&self) -> u64 {
        self.execute_base
    }

    #[inline]
    pub(in crate::runtime) fn owner_offset(&self, pc: u64) -> Option<u32> {
        let offset = u32::try_from(pc.checked_sub(self.execute_base)?).ok()?;
        (offset < self.code_len).then_some(offset)
    }

    pub(in crate::runtime) fn decode_recovery(&self) -> Result<RecoveryTable, RecoveryError> {
        RecoveryTable::decode(self.entry, &self.recovery)
    }

    pub(in crate::runtime) fn atomic_resume(&self, pc: u64) -> Option<u32> {
        self.atomic_resumes
            .binary_search_by_key(&pc, |(p, _)| *p)
            .ok()
            .map(|index| self.atomic_resumes[index].1)
    }
}

pub(in crate::runtime) struct SingleStepScratch {
    _fd: OwnedFd,
    write: MmapRegion,
    execute: MmapRegion,
    capacity: usize,
}

impl SingleStepScratch {
    #[inline]
    pub(in crate::runtime) fn capacity_bytes() -> usize {
        rustix::param::page_size().max(16384)
    }

    pub(in crate::runtime) fn new() -> io::Result<Self> {
        let capacity = Self::capacity_bytes();
        let fd = memfd_create(c"shim-single-step", MemfdFlags::CLOEXEC)?;
        ftruncate(&fd, capacity as u64)?;
        // SAFETY: `fd` 为刚创建且扩展至 `capacity` 字节的独立 memfd，建立独立 RW/RX 共享视图。
        let write = unsafe {
            MmapRegion::shared_file(&fd, capacity, ProtFlags::READ | ProtFlags::WRITE, 0)?
        };
        // SAFETY: 同上；若建立失败，`write` 自动析构。
        let execute = unsafe {
            MmapRegion::shared_file(&fd, capacity, ProtFlags::READ | ProtFlags::EXEC, 0)?
        };
        Ok(Self {
            _fd: fd,
            write,
            execute,
            capacity,
        })
    }

    /// 将单个 `SoftMmuMode::SingleStep` 产物覆盖写入本线程暂存页并同步 D/I 缓存。
    pub(in crate::runtime) fn publish(
        &mut self,
        artifact: &Artifact,
    ) -> io::Result<ScratchExecutable> {
        artifact
            .target()
            .validate_host(Arena::host_features())
            .map_err(|error| io::Error::new(io::ErrorKind::Unsupported, error))?;
        let code = artifact.code();
        if code.is_empty() || code.len() > self.capacity {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "single-step artifact size {} exceeds scratch page capacity {}",
                    code.len(),
                    self.capacity
                ),
            ));
        }
        let code_len =
            u32::try_from(code.len()).map_err(|_| io::Error::other("scratch code length"))?;
        let recovery = artifact.encode_recovery().map_err(io::Error::other)?;
        let write = self.write.as_u8_ptr();
        let execute = self.execute.as_u8_ptr();
        // SAFETY: `self` 归当前线程独占，且 `code.len() <= self.capacity`，无并发读者执行旧码。
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), write, code.len());
            asm::publish(write, execute, code.len());
        }
        Ok(ScratchExecutable {
            entry: artifact.entry(),
            isa: artifact.source().isa(),
            target: artifact.target(),
            execute_base: execute as u64,
            code_len,
            recovery,
            atomic_resumes: artifact.atomic_resumes().to_vec().into_boxed_slice(),
        })
    }
}
