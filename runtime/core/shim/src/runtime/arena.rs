//! 追加发布的双映射代码区；Mapping 随最后一个 Arena/Executable 释放。
mod owners;

use super::{Executable, JumpTables, asm};
use crate::{
    backend::{Artifact, ExitSlot, MaterializedPackage},
    source::{Isa, Source},
    target::{A64Features, Target},
};
use owners::Owners;
use std::{
    collections::HashMap,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr::NonNull,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) struct Mapping {
    pub(super) write: NonNull<libc::c_void>,
    pub(super) execute: NonNull<libc::c_void>,
    pub(super) bytes: usize,
    owners: Owners,
    /// 代码发布与整体回收的原子代际（初值 1）；执行线程读到变化时才在入场执行 ISB。
    pub(super) code_epoch: AtomicU64,
}

// SAFETY: 写视图只由唯一 Arena 在 &mut self 下访问，执行者只能观察已发布区间；
// 已发布的指令不再修改，只有常数出口槽经原子写入。Arc 保持两份映射活到最后
// 一个执行者退出。
unsafe impl Send for Mapping {}
// SAFETY: 同上。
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

/// 代码区发布所需的借用视图：编译产物与持久缓存命中包共用同一条发布与构造路径。
pub(super) struct PublishData<'a> {
    pub entry: u64,
    pub source: &'a Source,
    pub deferred: &'a [u64],
    pub target: Target,
    pub code: &'a [u8],
    pub recovery: &'a [u8],
    pub chain_offset: Option<u32>,
    pub atomic_resumes: &'a [(u64, u32)],
    pub exit_slots: &'a [ExitSlot],
}

impl<'a> PublishData<'a> {
    fn from_artifact(artifact: &'a Artifact, recovery: &'a [u8]) -> Self {
        Self {
            entry: artifact.entry(),
            source: artifact.source(),
            deferred: artifact.deferred(),
            target: artifact.target(),
            code: artifact.code(),
            recovery,
            chain_offset: artifact.chain_offset(),
            atomic_resumes: artifact.atomic_resumes(),
            exit_slots: artifact.exit_slots(),
        }
    }

    fn from_materialized(package: &'a MaterializedPackage) -> Self {
        Self {
            entry: package.entry,
            source: &package.source,
            deferred: &package.deferred,
            target: package.target,
            code: &package.code,
            recovery: &package.recovery,
            chain_offset: package.chain_offset,
            atomic_resumes: &package.atomic_resumes,
            exit_slots: &package.exit_slots,
        }
    }
}

impl Arena {
    pub(super) fn host_features() -> A64Features {
        static FEATURES: OnceLock<A64Features> = OnceLock::new();
        *FEATURES.get_or_init(|| {
            // SAFETY: getauxval(AT_HWCAP) 无内存安全前提。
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
        // SAFETY: sysconf(_SC_PAGESIZE) 无内存安全前提。
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size =
            usize::try_from(page_size).map_err(|_| io::Error::other("invalid page size"))?;
        if page_size == 0 || budget < page_size || !budget.is_multiple_of(page_size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "code budget must be a positive whole number of host pages",
            ));
        }
        // API 29 的 bionic 未提供 memfd_create 符号（API 30+）；直接使用 Linux 系统调用。
        // SAFETY: 传入静态以 NUL 结尾的名称与合法 MFD_CLOEXEC 标志。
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
        // SAFETY: memfd_create 刚成功返回独占的新文件描述符。
        let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
        let size = libc::off_t::try_from(budget)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "code budget overflow"))?;
        // SAFETY: `fd` 为刚创建的有效 memfd，`size` 已校验非负。
        if unsafe { libc::ftruncate(fd.as_raw_fd(), size) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` 为刚按 `budget` 扩展的有效 memfd，映射独立虚拟区间。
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
        // SAFETY: 同上；建立同一 memfd 的只读可执行别名映射。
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
            // SAFETY: `write` 刚由本次 `mmap` 成功返回且尚未对外暴露。
            unsafe {
                libc::munmap(write, budget);
            }
            return Err(error);
        }
        let owners = match Owners::new(budget, page_size) {
            Ok(owners) => owners,
            Err(error) => {
                // SAFETY: `write` 与 `execute` 刚由本次 `mmap` 成功返回且尚未对外暴露。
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
                code_epoch: AtomicU64::new(1),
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
        // SAFETY: 沿用 `rewind` 调用方保证的排空前提。
        unsafe { self.rewind_inner(mark, false) }
    }

    /// 与 [`Self::rewind`] 相同，但在地址空间整窗释放时释放全部历史跳转表叶映射。
    ///
    /// # Safety
    /// 同 [`Self::rewind`]。
    pub(super) unsafe fn rewind_releasing_leaves(&mut self, mark: usize) -> io::Result<()> {
        // SAFETY: 沿用 `rewind_releasing_leaves` 调用方保证的排空前提。
        unsafe { self.rewind_inner(mark, true) }
    }

    unsafe fn rewind_inner(&mut self, mark: usize, release_leaves: bool) -> io::Result<()> {
        assert!(mark <= self.used, "rewind beyond the published end");
        if let Some(links) = &mut self.links {
            if release_leaves {
                // SAFETY: 调用方已排空全部执行者，不再有任何线程读取跳转表或其叶映射。
                unsafe { links.tables.reset() }?;
            } else {
                // SAFETY: 调用方已排空全部执行者，不再有任何线程读取跳转表。
                unsafe { links.tables.clear() }?;
            }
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
        // SAFETY: 调用方已排空全部执行者且 `mark` 之后的产物已撤销，无并发 `Owners::find`。
        unsafe { self.mapping.owners.truncate(mark, self.page_size) }?;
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
        self.mapping.code_epoch.fetch_add(1, Ordering::Release);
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
        self.publish_with(&PublishData::from_artifact(artifact, &recovery), true)
    }

    /// 与 [`Self::publish`] 相同，恢复表已由 [`Artifact::encode_recovery`] 在发布前编码，
    /// 所有者不必在自己的锁内编码。
    pub(super) fn publish_encoded(
        &mut self,
        artifact: &Artifact,
        recovery: &[u8],
    ) -> io::Result<Arc<Executable>> {
        self.publish_with(&PublishData::from_artifact(artifact, recovery), true)
    }

    /// 将已校验并完成重定位的持久缓存命中包直接发布进 L1，全程不解码恢复表。
    pub(super) fn publish_materialized(
        &mut self,
        package: &MaterializedPackage,
    ) -> io::Result<Arc<Executable>> {
        self.publish_with(&PublishData::from_materialized(package), true)
    }

    /// 常数出口槽写为离场桩且不随准入更新，出口总是回 Rust：供不带跳转表执行的
    /// 产物（取码探针），它们执行一条指令后必须停下。
    pub(super) fn publish_unlinked(&mut self, artifact: &Artifact) -> io::Result<Arc<Executable>> {
        let recovery = artifact.encode_recovery().map_err(io::Error::other)?;
        self.publish_with(&PublishData::from_artifact(artifact, &recovery), false)
    }

    fn publish_with(
        &mut self,
        data: &PublishData<'_>,
        linked: bool,
    ) -> io::Result<Arc<Executable>> {
        // Executable 的唯一构造口。条件、系统 HWCAP 和发布后的产物均不变，
        // 因而无需在每次 run 或每条 guest 指令里重复校验。
        data.target
            .validate_host(Self::host_features())
            .map_err(|error| io::Error::new(io::ErrorKind::Unsupported, error))?;
        let length = data.code.len();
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
        let executable = Arc::new(Executable::new(data, Arc::clone(&self.mapping), offset)?);
        // SAFETY: `offset + length <= self.mapping.bytes`，两端偏移均位于映射内。
        let write = unsafe { self.mapping.write.as_ptr().cast::<u8>().add(offset) };
        // SAFETY: 同上。
        let execute = unsafe { self.mapping.execute.as_ptr().cast::<u8>().add(offset) };
        // SAFETY: 已发布的指令永不重写；只持有映射的私有写视图，`write..write + length` 不与 `data.code` 重叠。
        unsafe { std::ptr::copy_nonoverlapping(data.code.as_ptr(), write, length) };
        // 槽值只由代码区决定，不取产物里的字节（测试会在任意字放 BRK）。
        let mut links = self.links.as_mut().filter(|_| linked);
        for slot in data.exit_slots {
            let at = offset + slot.offset as usize;
            let vacant = slot
                .vacant
                .map_or(0, |vacant| execute as u64 + u64::from(vacant));
            let entry = links
                .as_ref()
                .map_or(0, |links| links.tables.get(slot.isa, slot.pc));
            Self::store_slot(&self.mapping, at, if entry == 0 { vacant } else { entry });
            if let Some(links) = &mut links {
                links
                    .slots
                    .entry((slot.isa, slot.pc))
                    .or_default()
                    .push((at, vacant));
            }
        }
        // SAFETY: `write` 与 `execute` 指向同一 memfd 映射中刚写入的 `length` 字节范围。
        unsafe { asm::publish(write, execute, length) };
        self.used += consumed;
        // SAFETY: 只有本 Arena 在 &mut 下追加；起点按 ALIGN 对齐且严格递增，consumed > 0。
        unsafe {
            self.mapping
                .owners
                .push(offset, consumed, Arc::as_ptr(&executable));
        }
        self.mapping.code_epoch.fetch_add(1, Ordering::Release);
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

    /// 跳转表中 (isa, pc) 当前准入产物的直接借用，避免热路径原子 Arc 计数操作。
    ///
    /// # Safety
    /// 调用方在整个返回引用存续期间持执行许可：撤销与回收的产物由所有者保留到写许可排空执行者之后。
    #[inline]
    pub(super) unsafe fn get_ref(&self, isa: Isa, pc: u64) -> Option<&Executable> {
        let entry = self.tables.get(isa, pc);
        if entry == 0 {
            return None;
        }
        // SAFETY: 见函数前提。
        let (executable, _) = unsafe { self.mapping.owner(entry) }?;
        Some(executable)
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

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: write 与 execute 由 Arena::create 创建并随 Mapping 释放；owners 自行解除映射。
        unsafe {
            libc::munmap(self.write.as_ptr(), self.bytes);
            libc::munmap(self.execute.as_ptr(), self.bytes);
        }
    }
}
