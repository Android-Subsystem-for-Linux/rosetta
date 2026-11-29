//! 追加发布的双映射代码区；Mapping 随最后一个 Arena/Executable 释放。
use super::{Executable, JumpTables, asm};
use crate::{backend::Artifact, source::Isa, target::A64Features};
use std::{
    collections::HashMap,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr::NonNull,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

pub(super) struct Mapping {
    pub(super) write: NonNull<libc::c_void>,
    pub(super) execute: NonNull<libc::c_void>,
    pub(super) bytes: usize,
    owners: Owners,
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

// 写视图只由唯一 Arena 在 &mut self 下访问，执行者只能观察已发布区间；
// 已发布的指令不再修改，只有常数出口槽经原子写入。Arc 保持两份映射活到最后
// 一个执行者退出。
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

/// 有界、追加发布的双映射代码区；一个代码区服务多份产物。满额返回
/// `OutOfMemory`，由所有者决定是否整体回收（见 `rewind`）。
pub struct Arena {
    mapping: Arc<Mapping>,
    fd: OwnedFd,
    page_size: usize,
    used: usize,
    links: Option<Links>,
}

/// 接入的跳转表与常数出口槽。槽值是目标在表中的入口，未准入时是本槽的离场桩：
/// 准入、撤销与回收都经 Arena 同时改写两者；只写数据，已发布的指令不变。
struct Links {
    tables: Arc<JumpTables>,
    /// 目标 (ISA, PC) → 读取它的出口槽在代码区中的偏移与离场桩的执行地址。
    slots: HashMap<(Isa, u64), Vec<(usize, u64)>>,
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

    /// 入口经 [`Self::admit`] 写进 tables，常数出口槽随之更新；执行时须传入同一组表。
    pub fn linked(budget: usize, tables: Arc<JumpTables>) -> io::Result<Self> {
        Self::create(
            budget,
            Some(Links {
                tables,
                slots: HashMap::new(),
            }),
        )
    }

    fn create(budget: usize, links: Option<Links>) -> io::Result<Self> {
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
            }),
            fd,
            page_size,
            used: 0,
            links,
        })
    }

    /// 产物起点按缓存行对齐，产物内的循环头对齐因此与前面发布了多少字节无关；
    /// 登记表容量按最小产物占用预留。
    const ALIGN: usize = 64;

    pub fn remaining(&self) -> usize {
        self.mapping.bytes - self.used
    }

    #[cfg(test)]
    pub(super) fn backing_blocks(&self) -> io::Result<i64> {
        let stat = rustix::fs::fstat(&self.fd)?;
        Ok(stat.st_blocks)
    }

    /// 已发布字节的末尾，供所有者记录回收点。
    pub(super) fn used(&self) -> usize {
        self.used
    }

    #[cfg(test)]
    pub(super) fn exit_slots_for(&self, isa: Isa, pc: u64) -> &[(usize, u64)] {
        self.links
            .as_ref()
            .and_then(|links| links.slots.get(&(isa, pc)))
            .map_or(&[], Vec::as_slice)
    }

    #[cfg(test)]
    pub(super) fn read_slot(&self, offset: usize) -> u64 {
        // SAFETY: offset 来自本 Arena 已发布的出口槽，8 字节对齐且在映射范围内。
        unsafe {
            AtomicU64::from_ptr(
                self.mapping
                    .execute
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast(),
            )
            .load(Ordering::Acquire)
        }
    }

    /// 把分配点退回 `mark`，此后的空间被新产物覆盖；接入的跳转表整体清空，
    /// 其余出口槽随之改回离场桩。
    ///
    /// # Safety
    /// 在 `mark` 之后发布的 Executable 不得再被执行或读取机器码：调用方
    /// 已撤销它们的目录与索引，且没有执行者处在原生代码中。仍存活的
    /// Executable 句柄只保持映射，不得再交给执行线程。
    pub(super) unsafe fn rewind(&mut self, mark: usize) -> io::Result<()> {
        assert!(mark <= self.used, "rewind beyond the published end");
        if let Some(links) = &mut self.links {
            links.tables.clear()?;
            links.slots.retain(|_, slots| {
                slots.retain(|&(slot, _)| slot < mark);
                !slots.is_empty()
            });
            if links.slots.is_empty() {
                links.slots.shrink_to_fit();
            }
            for &(slot, vacant) in links.slots.values().flatten() {
                Self::store_slot(&self.mapping, slot, vacant);
            }
        }
        self.mapping.owners.truncate(mark, self.page_size)?;
        let page_start = mark.next_multiple_of(self.page_size);
        if page_start < self.mapping.bytes {
            let length = self.mapping.bytes - page_start;
            // SAFETY: fd 是 memfd（shmem），调用方已排空全部执行者，page_start 之后无活代码。
            if unsafe {
                libc::fallocate(
                    self.fd.as_raw_fd(),
                    libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                    page_start as libc::off_t,
                    length as libc::off_t,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        self.used = mark;
        Ok(())
    }

    pub(super) fn admissions(&self) -> Admissions {
        let links = self
            .links
            .as_ref()
            .expect("admissions require a linked arena");
        Admissions {
            mapping: Arc::clone(&self.mapping),
            tables: Arc::clone(&links.tables),
        }
    }

    /// 准入：表项与读取 pc 的全部常数出口槽都写为 entry。调用方持 Code 锁，
    /// entry 的产物由所有者持有到撤销后的静止点。
    pub(super) fn admit(&mut self, isa: Isa, pc: u64, entry: u64) -> io::Result<()> {
        let links = self
            .links
            .as_ref()
            .expect("admission requires a linked arena");
        links.tables.insert(isa, pc, entry)?;
        for &(slot, _) in links.slots.get(&(isa, pc)).into_iter().flatten() {
            Self::store_slot(&self.mapping, slot, entry);
        }
        Ok(())
    }

    /// 撤下仍指向 entry 的表项，同址已有新产物时保持不动；撤下时读取 pc 的出口槽
    /// 一并改回离场桩。仍在旧机器码中的线程在下一个出口经离场桩回 Rust。
    pub(super) fn withdraw(&mut self, isa: Isa, pc: u64, entry: u64) {
        let links = self
            .links
            .as_ref()
            .expect("withdrawal requires a linked arena");
        if links.tables.remove(isa, pc, entry) {
            for &(slot, vacant) in links.slots.get(&(isa, pc)).into_iter().flatten() {
                Self::store_slot(&self.mapping, slot, vacant);
            }
        }
    }

    fn store_slot(mapping: &Mapping, slot: usize, value: u64) {
        // SAFETY: 槽在已发布产物内、8 字节对齐（产物起点 64 字节对齐）；Rust 侧只经
        // 本原子写入访问已发布的槽。Release 使生成码读到入口时，目标代码的发布维护
        // 已经完成。
        unsafe {
            AtomicU64::from_ptr(mapping.write.as_ptr().cast::<u8>().add(slot).cast())
                .store(value, Ordering::Release);
        }
    }

    /// 发布并登记产物；返回的 Arc 地址就是信号处理找回的产物。常数出口槽填入
    /// 目标当前的入口，此后随准入与撤销更新。
    pub fn publish(&mut self, artifact: &Artifact) -> io::Result<Arc<Executable>> {
        let recovery = artifact.encode_recovery().map_err(io::Error::other)?;
        self.publish_with(artifact, &recovery, true)
    }

    /// 与 [`Self::publish`] 相同，恢复表已由 [`Artifact::encode_recovery`] 在发布前编码，
    /// 所有者不必在自己的锁内编码。
    pub(super) fn publish_encoded(
        &mut self,
        artifact: &Artifact,
        recovery: &[u8],
    ) -> io::Result<Arc<Executable>> {
        self.publish_with(artifact, recovery, true)
    }

    /// 常数出口槽写为离场桩且不随准入更新，出口总是回 Rust：供不带跳转表执行的
    /// 产物（取码探针），它们执行一条指令后必须停下。
    pub(super) fn publish_unlinked(&mut self, artifact: &Artifact) -> io::Result<Arc<Executable>> {
        let recovery = artifact.encode_recovery().map_err(io::Error::other)?;
        self.publish_with(artifact, &recovery, false)
    }

    fn publish_with(
        &mut self,
        artifact: &Artifact,
        recovery: &[u8],
        linked: bool,
    ) -> io::Result<Arc<Executable>> {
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
        let executable = Arc::new(Executable::new(
            artifact,
            recovery,
            Arc::clone(&self.mapping),
            offset,
        )?);
        let write = unsafe { self.mapping.write.as_ptr().cast::<u8>().add(offset) };
        let execute = unsafe { self.mapping.execute.as_ptr().cast::<u8>().add(offset) };
        // 已发布的指令永不重写；只持有映射的私有写视图，不对外暴露写指针。
        unsafe { std::ptr::copy_nonoverlapping(artifact.code().as_ptr(), write, length) };
        // 槽值只由代码区决定，不取产物里的字节（测试会在任意字放 BRK）。
        let isa = artifact.source().isa();
        let mut links = self.links.as_mut().filter(|_| linked);
        for slot in artifact.exit_slots() {
            let at = offset + slot.offset as usize;
            let vacant = execute as u64 + u64::from(slot.vacant);
            let entry = links
                .as_ref()
                .map_or(0, |links| links.tables.get(isa, slot.pc));
            Self::store_slot(&self.mapping, at, if entry == 0 { vacant } else { entry });
            if let Some(links) = &mut links {
                links
                    .slots
                    .entry((isa, slot.pc))
                    .or_default()
                    .push((at, vacant));
            }
        }
        unsafe { asm::publish(write, execute, length) };
        self.used += consumed;
        // SAFETY: 只有本 Arena 在 &mut 下追加；起点严格递增。
        unsafe { self.mapping.owners.push(offset, Arc::as_ptr(&executable)) };
        Ok(executable)
    }
}

/// 跳转表与产物登记表的共享视图：执行线程不取所有者的锁，就能找回生成码
/// 衔接时会到达的同一个产物。
pub(super) struct Admissions {
    mapping: Arc<Mapping>,
    tables: Arc<JumpTables>,
}

impl Admissions {
    pub(super) fn tables(&self) -> &Arc<JumpTables> {
        &self.tables
    }

    /// 跳转表中 (isa, pc) 当前准入的产物。
    ///
    /// # Safety
    /// 调用方持执行许可：撤销与回收的产物由所有者保留到写许可排空执行者之后。
    pub(super) unsafe fn get(&self, isa: Isa, pc: u64) -> Option<Arc<Executable>> {
        let entry = self.tables.get(isa, pc);
        if entry == 0 {
            return None;
        }
        // SAFETY: 见函数前提。
        let (executable, _) = unsafe { self.mapping.owner(entry) }?;
        // SAFETY: 登记项是所有者持有的 Arc 的 `Arc::as_ptr`，许可期间不会释放。
        unsafe {
            Arc::increment_strong_count(executable);
            Some(Arc::from_raw(executable))
        }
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
        (inside < executable.code_len()).then_some((executable, inside as u32))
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
    fn truncate(&self, mark: usize, page_size: usize) -> io::Result<()> {
        let keep = self.published().partition_point(|owner| owner.start < mark);
        self.len.store(keep, Ordering::Release);
        let used_bytes = (keep * size_of::<Owner>()).next_multiple_of(page_size);
        let total_bytes = self.capacity * size_of::<Owner>();
        if used_bytes < total_bytes {
            // SAFETY: 范围在本 Owners 匿名私有映射内；调用方已排空全部读者。
            if unsafe {
                libc::madvise(
                    self.entries.as_ptr().cast::<u8>().add(used_bytes).cast(),
                    total_bytes - used_bytes,
                    libc::MADV_DONTNEED,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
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
