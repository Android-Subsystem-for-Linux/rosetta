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
        atomic::{AtomicU32, AtomicU64, Ordering},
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
// 已发布的指令中仅常数出口分支槽按 ARMv8 B2.2.5 经原子写入与 DC CVAU/IC IVAU 改写，
// 原始数据槽经原子写入。Arc 保持两份映射活到最后一个执行者退出。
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

/// 代码区中随跳转表准入/撤销改写的常数出口位点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinkSite {
    /// 出口原地的 4 字节 ARM64 `B` 指令；撤销时恢复跳往离场桩执行地址 `vacant`。
    Branch { offset: usize, vacant: u64 },
    /// 产物末尾 8 字节对齐数据槽（跨 ISA `ldr x24, =>slot`）；撤销时写回 0。
    Data { offset: usize },
}

impl LinkSite {
    const fn offset(self) -> usize {
        match self {
            Self::Branch { offset, .. } | Self::Data { offset } => offset,
        }
    }
}

/// 接入的跳转表与常数出口位点。分支槽原地改写单条 `B` 指令，数据槽写 64 位入口地址；
/// 准入、撤销与回收都经 Arena 同步改写跳转表与对应位点。
struct Links {
    tables: Arc<JumpTables>,
    /// 目标 (ISA, PC) → 指向它的常数出口位点集合。
    slots: HashMap<(Isa, u64), Vec<LinkSite>>,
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
    pub x64_features: u8,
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
            x64_features: artifact.x64_features(),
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
            x64_features: package.x64_features,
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
        assert!(
            budget <= ExitSlot::MAX_BRANCH_SPAN,
            "code arena budget {budget} exceeds ARM64 B reach ({})",
            ExitSlot::MAX_BRANCH_SPAN,
        );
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
        let (write, execute) = Self::map_views(&fd, budget)?;
        let owners = match Owners::new(budget, page_size) {
            Ok(owners) => owners,
            Err(error) => {
                // SAFETY: `write` 与 `execute` 刚由本次 `mmap` 成功返回且尚未对外暴露。
                unsafe {
                    libc::munmap(write.as_ptr(), budget);
                    libc::munmap(execute.as_ptr(), budget);
                }
                return Err(error);
            }
        };
        Ok(Self {
            mapping: Arc::new(Mapping {
                write,
                execute,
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

    fn map_views(
        fd: &OwnedFd,
        budget: usize,
    ) -> io::Result<(NonNull<libc::c_void>, NonNull<libc::c_void>)> {
        let map = |prot| {
            // SAFETY: `fd` 为已扩展到 `budget` 的有效 memfd，映射独立虚拟区间。
            unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    budget,
                    prot,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    0,
                )
            }
        };
        let write = map(libc::PROT_READ | libc::PROT_WRITE);
        if write == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let execute = map(libc::PROT_READ | libc::PROT_EXEC);
        if execute == libc::MAP_FAILED {
            let error = io::Error::last_os_error();
            // SAFETY: `write` 刚由本次 `mmap` 成功返回且尚未对外暴露。
            unsafe { libc::munmap(write, budget) };
            return Err(error);
        }
        Ok((
            NonNull::new(write).expect("mmap write address"),
            NonNull::new(execute).expect("mmap execute address"),
        ))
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
    pub(super) fn exit_slots_for(&self, isa: Isa, pc: u64) -> &[LinkSite] {
        self.links
            .as_ref()
            .and_then(|links| links.slots.get(&(isa, pc)))
            .map_or(&[], Vec::as_slice)
    }

    #[cfg(test)]
    pub(super) fn read_word(&self, offset: usize) -> u32 {
        // SAFETY: offset 来自本 Arena 已发布产物，4 字节对齐且在映射范围内。
        unsafe { AtomicU32::from_ptr(self.mapping.execute_ptr(offset)).load(Ordering::Acquire) }
    }

    #[cfg(test)]
    pub(super) fn read_branch_target(&self, offset: usize) -> u64 {
        let word = self.read_word(offset);
        assert!(
            ExitSlot::is_branch_word(word),
            "expected ARM64 B instruction at offset {offset:#x}, got {word:#010x}"
        );
        let site_va = self.mapping.execute.as_ptr() as u64 + offset as u64;
        site_va.wrapping_add_signed(i64::from((word << 6) as i32 >> 6) * 4)
    }

    #[cfg(test)]
    pub(super) fn read_data_slot(&self, offset: usize) -> u64 {
        // SAFETY: offset 来自本 Arena 已发布的数据出口槽，8 字节对齐且在映射范围内。
        unsafe { AtomicU64::from_ptr(self.mapping.execute_ptr(offset)).load(Ordering::Acquire) }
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
                slots.retain(|&site| site.offset() < mark);
                !slots.is_empty()
            });
            if links.slots.is_empty() {
                links.slots.shrink_to_fit();
            }
            Self::patch_sites(&self.mapping, links.slots.values().flatten().copied(), None);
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

    /// 准入：表项与读取 pc 的全部常数出口位点都指向 entry。调用方持 Code 锁，
    /// entry 的产物由所有者持有到撤销后的静止点。
    pub(super) fn admit(&mut self, isa: Isa, pc: u64, entry: u64) -> io::Result<()> {
        let links = self
            .links
            .as_ref()
            .expect("admission requires a linked arena");
        links.tables.insert(isa, pc, entry)?;
        if let Some(sites) = links.slots.get(&(isa, pc)) {
            Self::patch_sites(&self.mapping, sites.iter().copied(), Some(entry));
        }
        Ok(())
    }

    /// 撤下仍指向 entry 的表项，同址已有新产物时保持不动；撤下时指向 pc 的出口位点
    /// 一并改回离场桩（数据槽写 0）。仍在旧机器码中的线程在下一个出口经离场桩回 Rust。
    pub(super) fn withdraw(&mut self, isa: Isa, pc: u64, entry: u64) {
        let links = self
            .links
            .as_ref()
            .expect("withdrawal requires a linked arena");
        if links.tables.remove(isa, pc, entry)
            && let Some(sites) = links.slots.get(&(isa, pc))
        {
            Self::patch_sites(&self.mapping, sites.iter().copied(), None);
        }
    }

    /// 批量撤下多组 `(isa, pc, entry)` 的表项与常数出口位点，将全部改写分支的
    /// `DC CVAU` / `IC IVAU` 屏障合并为单次 `DSB ISH` 与单次 `DSB ISH + ISB`。
    pub(super) fn withdraw_batch(&mut self, entries: impl IntoIterator<Item = (Isa, u64, u64)>) {
        let links = self
            .links
            .as_ref()
            .expect("withdrawal requires a linked arena");
        let mut branches = Vec::new();
        for (isa, pc, entry) in entries {
            if links.tables.remove(isa, pc, entry) {
                for &site in links.slots.get(&(isa, pc)).into_iter().flatten() {
                    if let Some(execute_va) = Self::patch_site(&self.mapping, site, None) {
                        branches.push(execute_va);
                    }
                }
            }
        }
        Self::finish_branch_icache(branches);
    }

    fn store_data_slot(mapping: &Mapping, slot: usize, value: u64) {
        // SAFETY: 槽在已发布产物内、8 字节对齐；Release 使生成码读到入口时目标发布已完成。
        unsafe { AtomicU64::from_ptr(mapping.write_ptr(slot)).store(value, Ordering::Release) };
    }

    fn store_branch_word(mapping: &Mapping, slot: usize, word: u32) {
        // SAFETY: 位点在已发布产物内、4 字节对齐；ARMv8 B2.2.5 允许并发下原子改写 `B` 指令。
        unsafe { AtomicU32::from_ptr(mapping.write_ptr(slot)).store(word, Ordering::Release) };
    }

    fn patch_site(mapping: &Mapping, site: LinkSite, target: Option<u64>) -> Option<u64> {
        match site {
            LinkSite::Branch { offset, vacant } => {
                let write_va = mapping.write.as_ptr() as u64 + offset as u64;
                let execute_va = mapping.execute.as_ptr() as u64 + offset as u64;
                // 目标落在 Arena ±128 MiB 之外（如 libasl.core.shim.so 的 shim_interwork_bridge_return）
                // 时回退离场桩，由 JumpTables 动态跳转。
                let word = target
                    .and_then(|target| ExitSlot::encode_branch(execute_va, target))
                    .unwrap_or_else(|| {
                        ExitSlot::encode_branch(execute_va, vacant)
                            .expect("arena budget fits ARM64 B reach")
                    });
                Self::store_branch_word(mapping, offset, word);
                // SAFETY: `write_va` 指向本 Arena 有效写映射内刚写入的 4 字节指令。
                unsafe { asm::clean_dcache_line(write_va) };
                Some(execute_va)
            }
            LinkSite::Data { offset } => {
                Self::store_data_slot(mapping, offset, target.unwrap_or(0));
                None
            }
        }
    }

    fn patch_sites(
        mapping: &Mapping,
        sites: impl Iterator<Item = LinkSite> + Clone,
        target: Option<u64>,
    ) {
        let mut any_branch = false;
        for site in sites.clone() {
            if Self::patch_site(mapping, site, target).is_some() {
                any_branch = true;
            }
        }
        if any_branch {
            let execute_base = mapping.execute.as_ptr() as u64;
            Self::finish_branch_icache(sites.filter_map(|site| match site {
                LinkSite::Branch { offset, .. } => Some(execute_base + offset as u64),
                LinkSite::Data { .. } => None,
            }));
        }
    }

    fn finish_branch_icache(execute_vas: impl IntoIterator<Item = u64>) {
        let mut iter = execute_vas.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        // SAFETY: 调用方已对本批所有改写分支完成原子写与 DC CVAU(write_va)。
        unsafe { asm::dsb_ish() };
        for execute_va in iter {
            // SAFETY: `execute_va` 为同一 memfd 的执行映射地址，覆盖 VIPT L1I 别名。
            unsafe { asm::invalidate_icache_line(execute_va) };
        }
        // SAFETY: 本批所有改写分支已完成 IC IVAU，执行单次 DSB ISH + ISB 完成全局同步。
        unsafe { asm::finish_icache_sync() };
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
        // SAFETY: 只持有映射的私有写视图，`write..write + length` 尚未对外暴露且不与 `data.code` 重叠。
        unsafe { std::ptr::copy_nonoverlapping(data.code.as_ptr(), write, length) };
        self.install_exit_slots(data, offset, execute as u64, linked);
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

    /// 填入新发布产物的常数出口位点并按需登记；若恢复测试以 `Artifact::with_trap` 在分支位点
    /// 写入了 BRK，则保持原样且不登记，避免后续准入/撤销覆盖断点。
    fn install_exit_slots(
        &mut self,
        data: &PublishData<'_>,
        offset: usize,
        execute_base: u64,
        linked: bool,
    ) {
        let mut links = self.links.as_mut().filter(|_| linked);
        for slot in data.exit_slots {
            let at = offset + slot.offset as usize;
            let entry = links
                .as_ref()
                .map_or(0, |links| links.tables.get(slot.isa, slot.pc));
            let site = if let Some(vacant) = slot.branch_vacant() {
                let initial = u32::from_le_bytes(
                    data.code[slot.offset as usize..slot.offset as usize + 4]
                        .try_into()
                        .expect("validated branch exit slot"),
                );
                if !ExitSlot::is_branch_word(initial) {
                    continue;
                }
                let site_va = execute_base + u64::from(slot.offset);
                let vacant_va = execute_base + u64::from(vacant);
                if entry != 0
                    && let Some(word) = ExitSlot::encode_branch(site_va, entry)
                {
                    Self::store_branch_word(&self.mapping, at, word);
                }
                LinkSite::Branch {
                    offset: at,
                    vacant: vacant_va,
                }
            } else {
                Self::store_data_slot(&self.mapping, at, entry);
                LinkSite::Data { offset: at }
            };
            if let Some(links) = &mut links {
                links
                    .slots
                    .entry((slot.isa, slot.pc))
                    .or_default()
                    .push(site);
            }
        }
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
    /// 写视图内偏移 `offset` 处的类型指针。
    ///
    /// # Safety
    /// 调用方保证 `offset` 在 `0..self.bytes` 内且满足 `T` 的对齐与长度要求。
    unsafe fn write_ptr<T>(&self, offset: usize) -> *mut T {
        // SAFETY: 由调用方保证范围与对齐。
        unsafe { self.write.as_ptr().cast::<u8>().add(offset).cast() }
    }

    #[cfg(test)]
    unsafe fn execute_ptr<T>(&self, offset: usize) -> *mut T {
        // SAFETY: 由调用方保证范围与对齐。
        unsafe { self.execute.as_ptr().cast::<u8>().add(offset).cast() }
    }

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
