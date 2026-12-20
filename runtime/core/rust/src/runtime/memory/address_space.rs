//! 唯一地址空间：低位 guest 窗口、高位 stub 私有投影与映射记录。
mod projection;
mod protocol;
mod source;
mod update;
mod watch;

use super::{
    Reservation,
    ledger::{Entry, Ledger},
};
use crate::runtime::files::{FileResource, Table};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Range,
    sync::{Arc, atomic::AtomicUsize},
};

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
    /// 缓存当前进程 PID，避免 `process_vm_readv` 回退路径每次调用 `getpid()`。
    pid: libc::pid_t,
}

const _: () = assert!(AddressSpace::PAGE_SIZE == 4096);

impl AddressSpace {
    pub(in crate::runtime) const PAGE_SIZE: u64 = crate::runtime::abi::PAGE_SIZE;

    /// 容量必须已满足调用方的 minimum_capacity 承诺，不自动缩小。
    /// 此地址空间承接既定的 4KiB guest/shared ABI，不能在 16KiB 宿主页上
    /// 静默扩大两个权限不同的 4KiB 共享页。
    pub fn new(capacity: usize, stub: Range<u64>, files: Arc<Table>) -> io::Result<Self> {
        let page_size = rustix::param::page_size();
        if page_size as u64 != Self::PAGE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "hosted address space requires 4KiB host pages",
            ));
        }
        if capacity == 0
            || !capacity.is_multiple_of(Self::PAGE_SIZE as usize)
            || stub.start < capacity as u64
            || stub.start >= stub.end
            || !stub.start.is_multiple_of(Self::PAGE_SIZE)
            || !stub.end.is_multiple_of(Self::PAGE_SIZE)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let stub_bytes = usize::try_from(stub.end - stub.start)
            .map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        Ok(Self {
            guest: Some(Reservation::new(capacity)?),
            stub: Some(Reservation::new(stub_bytes)?),
            stub_start: stub.start,
            files,
            ledger: Some(Ledger::new()),
            watched: BTreeSet::new(),
            folded_readonly: BTreeSet::new(),
            watched_count: Arc::new(AtomicUsize::new(0)),
            faults: BTreeMap::new(),
            execution: None,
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
        match number {
            libc::SYS_mmap => {
                // SAFETY: 遵循本方法的调用方同步契约。
                unsafe { self.map(args) }.map(|address| address as i64)
            }
            libc::SYS_mprotect => i32::try_from(args[2])
                .map_err(|_| MappingError::System(io::Error::from_raw_os_error(libc::EINVAL)))
                .and_then(|protection| {
                    // SAFETY: 遵循本方法的调用方同步契约。
                    unsafe { self.protect(args[0], args[1], protection) }.map(|()| 0)
                }),
            libc::SYS_munmap => {
                // SAFETY: 遵循本方法的调用方同步契约。
                unsafe { self.unmap(args[0], args[1]) }.map(|()| 0)
            }
            _ => Err(MappingError::System(io::Error::from_raw_os_error(
                libc::ENOSYS,
            ))),
        }
    }

    pub fn window_base(&self) -> io::Result<u64> {
        self.live()?;
        Ok(self.guest.as_ref().expect("live guest").base())
    }

    pub fn capacity(&self) -> io::Result<u64> {
        self.live()?;
        Ok(self.guest.as_ref().expect("live guest").capacity() as u64)
    }

    pub fn mapping(&self, address: u64) -> io::Result<Option<Mapping<'_>>> {
        self.live()?;
        Ok(self
            .ledger
            .as_ref()
            .expect("live ledger")
            .get(address)
            .map(|(start, entry)| Mapping::from_entry(start, entry)))
    }

    pub fn mappings(&self) -> io::Result<impl Iterator<Item = Mapping<'_>>> {
        self.live()?;
        Ok(self
            .ledger
            .as_ref()
            .expect("live ledger")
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
        if self.guest.is_none() || self.stub.is_none() || self.ledger.is_none() {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "address space is no longer usable",
            ))
        } else {
            Ok(())
        }
    }

    fn ledger_error(error: super::ledger::LedgerError) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, error)
    }

    fn native_protection(protection: i32) -> i32 {
        // 原始 guest 执行权限留在区间簿；宿主只执行 Arena 的产物。
        protection & !libc::PROT_EXEC
    }
}
