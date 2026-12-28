//! 唯一地址空间：低位 guest 窗口、高位 stub 私有投影、映射记录与 16 KiB 子页虚拟化。
mod projection;
mod protocol;
mod reconcile;
mod source;
mod update;
mod watch;

pub(in crate::runtime) use reconcile::AliasResolution;

use super::{
    Reservation,
    alias_pool::AliasPool,
    ledger::{Entry, Ledger},
    subpage::SubpageTable,
};
use crate::runtime::files::{FileResource, Table};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Range,
    sync::{Arc, atomic::AtomicUsize},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostPageState {
    MixedSameBacking,
    MixedDisjoint,
}

pub(super) struct SubpageState {
    pub(super) table: SubpageTable,
    pub(super) pool: AliasPool,
    /// 仅跟踪处于 `M1`/`M2` 的非均匀 16 KiB 宿主页，保持 O(non-uniform) 内存占用。
    pub(super) non_uniform: BTreeMap<u64, HostPageState>,
}

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum MappingError {
    #[error(transparent)]
    System(#[from] io::Error),
    #[error("address space cannot continue: {original}; recovery: {recovery}")]
    Unusable {
        #[source]
        original: io::Error,
        recovery: io::Error,
    },
}

impl MappingError {
    pub fn original(&self) -> &io::Error {
        match self {
            Self::System(error)
            | Self::Unusable {
                original: error, ..
            } => error,
        }
    }
}

/// 借用真实映射记录；不复制资源所有者或建立第二份区间状态。
pub struct Mapping<'a> {
    pub range: Range<u64>,
    pub offset: u64,
    pub protection: i32,
    pub flags: i32,
    pub resource: Option<&'a Arc<FileResource>>,
}

impl<'a> Mapping<'a> {
    fn from_entry(start: u64, entry: &'a Entry) -> Self {
        Self {
            range: start..entry.end,
            offset: entry.offset,
            protection: entry.protection,
            flags: entry.flags,
            resource: entry.resource.as_ref(),
        }
    }
}

pub struct AddressSpace {
    // None 表示已放弃不能再证明归属的原生区域，绝不再整区 Drop 它。
    guest: Option<Reservation>,
    stub: Option<Reservation>,
    stub_start: u64,
    files: Arc<Table>,
    // None 表示真实原生失败后无法再提供可信的权限/来源记录。
    ledger: Option<Ledger>,
    /// 宿主映射已去掉写权限、用于发现代码或折叠数据写入的 guest 页。
    watched: BTreeSet<u64>,
    /// 已折叠数据的只读（无 PROT_WRITE）非协议页；映射编辑时触发暂停与撤销，
    /// 不进入 `watched`，从而 guest 误写只读页仍产生真实 SIGSEGV。
    folded_readonly: BTreeSet<u64>,
    /// 与 `watched.len()` 同步的原子计数，供 `State::sentry_writes` 无锁跳过。
    watched_count: Arc<AtomicUsize>,
    /// 监视页上的写故障次数；映射移除时清零。
    faults: BTreeMap<u64, u32>,
    /// 首次映射执行映像时固定的配置；整 guest 窗口归还时清除。
    execution: Option<Box<asl_abi_shim::ExecutionConfig>>,
    /// 逻辑宿主页大小（4096 或 16384；测试模拟 16 KiB 时为 16384）。
    host_page_size: u64,
    /// 仅在 `host_page_size > PAGE_SIZE`（16 KiB 宿主或模拟 16 KiB 测试）时分配；4 KiB 宿主为 `None`。
    subpage: Option<SubpageState>,
    /// 缓存当前进程 PID，避免 `process_vm_readv` 回退路径每次调用 `getpid()`。
    pid: libc::pid_t,
}

const _: () = assert!(AddressSpace::PAGE_SIZE == 4096);

impl AddressSpace {
    pub(in crate::runtime) const PAGE_SIZE: u64 = crate::runtime::abi::GUEST_PAGE_SIZE;

    /// 容量必须已满足调用方的 minimum_capacity 承诺，不自动缩小。
    /// 支持 4 KiB 与 16 KiB 宿主内核页，容量与 stub 边界须按真实宿主页对齐。
    pub fn new(capacity: usize, stub: Range<u64>, files: Arc<Table>) -> io::Result<Self> {
        let page_size = rustix::param::page_size() as u64;
        if !matches!(page_size, 4096 | 16384) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("hosted address space requires 4KiB or 16KiB host pages, got {page_size}"),
            ));
        }
        Self::new_with_page_size(capacity, stub, files, page_size, None)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn new_simulated_16k(
        capacity: usize,
        stub: Range<u64>,
        files: Arc<Table>,
        pool_bytes: usize,
        vma_budget: usize,
    ) -> io::Result<Self> {
        Self::new_with_page_size(capacity, stub, files, 16384, Some((pool_bytes, vma_budget)))
    }

    fn new_with_page_size(
        capacity: usize,
        stub: Range<u64>,
        files: Arc<Table>,
        page_size: u64,
        pool_override: Option<(usize, usize)>,
    ) -> io::Result<Self> {
        let real_page_size = rustix::param::page_size();
        if capacity == 0
            || !(capacity as u64).is_multiple_of(page_size)
            || stub.start < capacity as u64
            || stub.start >= stub.end
            || !stub.start.is_multiple_of(page_size)
            || !stub.end.is_multiple_of(page_size)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let stub_start = stub.start;
        let stub_bytes = usize::try_from(stub.end - stub.start)
            .map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        // 先于 guest 窗口分配 stub 与 16 KiB 子页控制结构（SubpageTable / AliasPool），
        // 使 Linux top-down mmap 将其置于 guest 窗口上方而非 `[window_base - 624 MiB, window_base)`；
        // 同时对大窗口（>= 1 GiB）加装上下各 4 GiB `PROT_NONE` 保护带（单 VMA、零 RSS），
        // 保证直接模式负 32 位符号扩展地址（如 `0xffffffffdeadbeef`）与上界溢出必然触发 SIGSEGV。
        const LARGE_WINDOW_GUARD_THRESHOLD: usize = 1 << 30;
        const LARGE_WINDOW_GUARD_BYTES: usize = 4 << 30;
        let stub = Reservation::new(stub_bytes)?;
        let subpage = if page_size > Self::PAGE_SIZE {
            let table = SubpageTable::new(capacity as u64, real_page_size)?;
            let pool = match pool_override {
                Some((pool_bytes, vma_budget)) => {
                    AliasPool::new_with_config(pool_bytes, page_size as usize, vma_budget)?
                }
                None => AliasPool::new(page_size as usize)?,
            };
            Some(SubpageState {
                table,
                pool,
                non_uniform: BTreeMap::new(),
            })
        } else {
            None
        };
        let guest = if capacity >= LARGE_WINDOW_GUARD_THRESHOLD {
            Reservation::new_guarded(capacity, LARGE_WINDOW_GUARD_BYTES, LARGE_WINDOW_GUARD_BYTES)?
        } else {
            Reservation::new(capacity)?
        };
        Ok(Self {
            guest: Some(guest),
            stub: Some(stub),
            stub_start,
            files,
            ledger: Some(Ledger::new()),
            watched: BTreeSet::new(),
            folded_readonly: BTreeSet::new(),
            watched_count: Arc::new(AtomicUsize::new(0)),
            faults: BTreeMap::new(),
            execution: None,
            host_page_size: page_size,
            subpage,
            pid: rustix::process::getpid().as_raw_pid(),
        })
    }

    /// 执行 `mmap` / `mprotect` / `munmap` 映射系统调用；非映射调用返回 `ENOSYS`。
    ///
    /// # Safety
    /// 调用方须保证代码相关编辑已在执行者暂停下进行，且返回 `MappingError::Unusable` 后不再继续使用本地址空间。
    pub unsafe fn apply_mapping_syscall(
        &mut self,
        number: libc::c_long,
        args: [u64; 6],
    ) -> Result<i64, MappingError> {
        // SAFETY: 独立/单线程调用方独占地址空间，等价于已排空并发执行者。
        unsafe { self.apply_mapping_syscall_with_suspend(number, args, true) }
    }

    /// 带暂停状态标志的映射系统调用入口，供 `State::dispatch` 通知 `AliasPool` 是否可立即回收槽位。
    ///
    /// # Safety
    /// 与 [`Self::apply_mapping_syscall`] 相同；`suspended == true` 时调用方须已持有 `RunControl::suspend()`。
    pub(in crate::runtime) unsafe fn apply_mapping_syscall_with_suspend(
        &mut self,
        number: libc::c_long,
        args: [u64; 6],
        suspended: bool,
    ) -> Result<i64, MappingError> {
        match number {
            libc::SYS_mmap => {
                // SAFETY: 遵循本方法的调用方同步契约。
                unsafe { self.map_with_suspend(args, suspended) }.map(|address| address as i64)
            }
            libc::SYS_mprotect => i32::try_from(args[2])
                .map_err(|_| MappingError::System(io::Error::from_raw_os_error(libc::EINVAL)))
                .and_then(|protection| {
                    // SAFETY: 遵循本方法的调用方同步契约。
                    unsafe { self.protect_with_suspend(args[0], args[1], protection, suspended) }
                        .map(|()| 0)
                }),
            libc::SYS_munmap => {
                // SAFETY: 遵循本方法的调用方同步契约。
                unsafe { self.unmap_with_suspend(args[0], args[1], suspended) }.map(|()| 0)
            }
            _ => Err(MappingError::System(io::Error::from_raw_os_error(
                libc::ENOSYS,
            ))),
        }
    }

    #[inline]
    pub(in crate::runtime) fn is_subpage_mode(&self) -> bool {
        self.subpage.is_some()
    }

    #[inline]
    pub(in crate::runtime) fn page_table_base(&self) -> u64 {
        self.subpage.as_ref().map_or(0, |s| s.table.base())
    }

    #[inline]
    pub(in crate::runtime) fn alias_pool_range(&self) -> Option<Range<u64>> {
        self.subpage
            .as_ref()
            .map(|s| s.pool.base()..s.pool.base() + s.pool.capacity() as u64)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn pte_for(&self, guest_addr: u64) -> Option<u64> {
        self.subpage
            .as_ref()
            .and_then(|s| s.table.load_guest(guest_addr))
    }

    #[cfg(test)]
    pub(in crate::runtime) fn alias_pool_vma_count(&self) -> usize {
        self.subpage.as_ref().map_or(0, |s| s.pool.vma_count())
    }

    #[cfg(test)]
    pub(in crate::runtime) fn alias_pool_live_slots(&self) -> usize {
        self.subpage
            .as_ref()
            .map_or(0, |s| s.pool.live_slot_count())
    }

    pub fn window_base(&self) -> io::Result<u64> {
        Ok(self.live_parts()?.0.base())
    }

    pub fn capacity(&self) -> io::Result<u64> {
        Ok(self.live_parts()?.0.capacity() as u64)
    }

    pub fn mapping(&self, address: u64) -> io::Result<Option<Mapping<'_>>> {
        Ok(self
            .live_parts()?
            .1
            .get(address)
            .map(|(start, entry)| Mapping::from_entry(start, entry)))
    }

    pub fn mappings(&self) -> io::Result<impl Iterator<Item = Mapping<'_>>> {
        Ok(self
            .live_parts()?
            .1
            .iter()
            .map(|(start, entry)| Mapping::from_entry(start, entry)))
    }

    pub(in crate::runtime) fn watched_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.watched_count)
    }

    pub(in crate::runtime) fn execution_config(&self) -> Option<&asl_abi_shim::ExecutionConfig> {
        self.execution.as_deref()
    }

    fn live(&self) -> io::Result<()> {
        self.live_parts().map(|_| ())
    }

    fn live_parts(&self) -> io::Result<(&Reservation, &Ledger)> {
        match (&self.guest, &self.stub, &self.ledger) {
            (Some(guest), Some(_), Some(ledger)) => Ok((guest, ledger)),
            _ => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "address space is no longer usable",
            )),
        }
    }

    fn ledger_error(error: super::ledger::LedgerError) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, error)
    }

    fn native_protection(protection: i32) -> i32 {
        // 原始 guest 执行权限留在区间簿；宿主只执行 Arena 的产物。
        protection & !libc::PROT_EXEC
    }

    #[cfg(test)]
    pub(in crate::runtime) fn host_page_size(&self) -> u64 {
        self.host_page_size
    }

    #[cfg(test)]
    pub(in crate::runtime) fn guest_host_va(&self, guest_addr: u64) -> u64 {
        let base = self.window_base().expect("live guest window");
        let Some(subpage) = self.subpage.as_ref() else {
            return base + guest_addr;
        };
        let pte = subpage.table.load((guest_addr >> 12) as usize);
        if pte == 0 {
            base + guest_addr
        } else {
            SubpageTable::translate_host(base, guest_addr, pte)
        }
    }

    /// 测试辅助：按 4 KiB 子页解析实际宿主映射（兼容 4 KiB 直映与 16 KiB `AliasPool`）后写入。
    ///
    /// # Safety
    /// 调用方须保证目标区间已建立可写映射且无并发执行者。
    #[cfg(test)]
    pub(in crate::runtime) unsafe fn write_guest_bytes(&self, guest_addr: u64, bytes: &[u8]) {
        let mut offset = 0usize;
        while offset < bytes.len() {
            let cur = guest_addr + offset as u64;
            let next_page = (cur & !(Self::PAGE_SIZE - 1)) + Self::PAGE_SIZE;
            let chunk = ((next_page - cur) as usize).min(bytes.len() - offset);
            let dst = self.guest_host_va(cur) as *mut u8;
            // SAFETY: 沿用调用方保证的独占可写前提，且 `chunk` 不跨 4 KiB 子页。
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr().add(offset), dst, chunk);
            }
            offset += chunk;
        }
    }
}
