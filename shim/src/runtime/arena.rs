//! 追加发布的双映射代码区；Mapping 随最后一个 Arena/Executable 释放。
use super::{Executable, JumpTables, asm};
use crate::{backend::Artifact, target::A64Features};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr::NonNull,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(super) struct Mapping {
    pub(super) write: NonNull<libc::c_void>,
    pub(super) execute: NonNull<libc::c_void>,
    pub(super) bytes: usize,
    owners: Owners,
    /// 发布时为常数出口填入叶槽地址的跳转表；随映射存活，生成码可能一直读它的叶。
    tables: Option<Arc<JumpTables>>,
}

/// 已发布产物按起点升序的登记表：信号处理按宿主 PC 二分找回所在产物，
/// 生成码不在产物间切换时记录当前产物（对应 Box64 的
/// FindDynablockFromNativeAddress）。只由 Arena 在 &mut 下追加，先写项再以
/// Release 发布长度；整体回收在排空全部执行者后截断。
struct Owners {
    entries: NonNull<Owner>,
    capacity: usize,
    len: AtomicUsize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Owner {
    start: usize,
    executable: *const Executable,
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

    /// 不接入跳转表：常数出口总是回 Rust。
    pub fn new(budget: usize) -> io::Result<Self> {
        Self::create(budget, None)
    }

    /// 常数出口直接读 tables 的叶槽；执行时须传入同一组表。
    pub fn linked(budget: usize, tables: Arc<JumpTables>) -> io::Result<Self> {
        Self::create(budget, Some(tables))
    }

    fn create(budget: usize, tables: Option<Arc<JumpTables>>) -> io::Result<Self> {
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
        let owners = match Owners::new(budget / Self::ALIGN) {
            Ok(owners) => owners,
            Err(error) => {
                unsafe {
                    libc::munmap(write, budget);
                    libc::munmap(execute, budget);
                }
                return Err(error);
            }
        };
        Ok(Self {
            mapping: Arc::new(Mapping {
                write: NonNull::new(write).expect("mmap write address"),
                execute: NonNull::new(execute).expect("mmap execute address"),
                bytes: budget,
                owners,
                tables,
            }),
            used: 0,
        })
    }

    /// 产物起点对齐；登记表容量按最小产物占用预留。
    const ALIGN: usize = 16;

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
        self.mapping.owners.truncate(mark);
        self.used = mark;
    }

    /// 发布并登记产物；返回的 Arc 地址就是信号处理找回的产物。
    pub fn publish(&mut self, artifact: Arc<Artifact>) -> io::Result<Arc<Executable>> {
        // Executable 的唯一构造口。条件、系统 HWCAP 和发布后的产物均不变，
        // 因而无需在每次 run 或每条 guest 指令里重复校验。
        artifact
            .target()
            .validate_host(Self::host_features())
            .map_err(|error| io::Error::new(io::ErrorKind::Unsupported, error))?;
        let length = artifact.code().len();
        let consumed = length
            .checked_add(Self::ALIGN - 1)
            .map(|n| n & !(Self::ALIGN - 1))
            .ok_or_else(|| io::Error::other("code size overflow"))?;
        if consumed > self.remaining() || self.mapping.owners.full() {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "code arena exhausted",
            ));
        }
        let offset = self.used;
        let write = unsafe { self.mapping.write.as_ptr().cast::<u8>().add(offset) };
        let execute = unsafe { self.mapping.execute.as_ptr().cast::<u8>().add(offset) };
        // 已发布区间永不重写；只持有映射的私有写视图，不对外暴露写指针。
        unsafe { std::ptr::copy_nonoverlapping(artifact.code().as_ptr(), write, length) };
        let isa = artifact.source().isa();
        for slot in artifact.exit_slots() {
            let address = match &self.mapping.tables {
                Some(tables) => tables.slot(isa, slot.pc)?,
                None => JumpTables::unlinked(),
            };
            // SAFETY: 槽在本产物的已写区间内，按 8 字节对齐（Arena 起点 16 字节对齐）。
            unsafe { write.add(slot.offset as usize).cast::<u64>().write(address) };
        }
        unsafe { asm::publish(write, execute, length) };
        self.used += consumed;
        let executable = Arc::new(Executable::new(artifact, Arc::clone(&self.mapping), offset));
        // SAFETY: 只有本 Arena 在 &mut 下追加；起点严格递增。
        unsafe { self.mapping.owners.push(offset, Arc::as_ptr(&executable)) };
        Ok(executable)
    }
}

impl Mapping {
    /// 宿主 PC 所在的已发布产物及其代码内偏移。
    ///
    /// # Safety
    /// 调用方正在执行该产物（或持有其 Arc），因而登记的 Executable 仍存活。
    pub(super) unsafe fn owner(&self, pc: u64) -> Option<(&Executable, u32)> {
        let offset = usize::try_from(pc.checked_sub(self.execute.as_ptr() as u64)?).ok()?;
        if offset >= self.bytes {
            return None;
        }
        let owner = self.owners.find(offset)?;
        // SAFETY: 见函数前提；登记项只指向本映射中的产物。
        let executable = unsafe { &*owner.executable };
        let inside = offset - owner.start;
        (inside < executable.artifact.code().len()).then_some((executable, inside as u32))
    }
}

impl Owners {
    fn new(capacity: usize) -> io::Result<Self> {
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                capacity * size_of::<Owner>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            entries: NonNull::new(address.cast()).expect("mmap owners address"),
            capacity,
            len: AtomicUsize::new(0),
        })
    }

    fn full(&self) -> bool {
        self.len.load(Ordering::Relaxed) == self.capacity
    }

    /// # Safety
    /// 唯一写者，start 大于全部已登记起点，且未满。
    unsafe fn push(&self, start: usize, executable: *const Executable) {
        let len = self.len.load(Ordering::Relaxed);
        assert!(len < self.capacity, "owner table full");
        // SAFETY: len 之后的项尚未发布，读者看不到这次写入。
        unsafe {
            self.entries
                .as_ptr()
                .add(len)
                .write(Owner { start, executable })
        };
        self.len.store(len + 1, Ordering::Release);
    }

    fn published(&self) -> &[Owner] {
        let len = self.len.load(Ordering::Acquire);
        // SAFETY: 前 len 项已完整写入并经 Release 发布。
        unsafe { std::slice::from_raw_parts(self.entries.as_ptr(), len) }
    }

    fn find(&self, offset: usize) -> Option<Owner> {
        let owners = self.published();
        let index = owners
            .partition_point(|owner| owner.start <= offset)
            .checked_sub(1)?;
        Some(owners[index])
    }

    /// 起点不小于 mark 的产物都已撤销且没有执行者。
    fn truncate(&self, mark: usize) {
        let keep = self.published().partition_point(|owner| owner.start < mark);
        self.len.store(keep, Ordering::Release);
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.write.as_ptr(), self.bytes);
            libc::munmap(self.execute.as_ptr(), self.bytes);
            libc::munmap(
                self.owners.entries.as_ptr().cast(),
                self.owners.capacity * size_of::<Owner>(),
            );
        }
    }
}
