//! 代码与折叠数据的写入发现：guest 可写的来源页与数据页在宿主上去掉写权限，
//! guest 写入以 SEGV_ACCERR 写故障报告。Box64 protectDB/unprotectDB 的同一机制；
//! 只覆盖本地址空间经该 VA 的写入，其它别名与 Sentry 写入由入场字节核对发现。
use super::*;

/// 页上写故障达到这个次数后不再折叠它的数据：频繁写入的页每次写入都要付出一次写
/// 故障、两次 mprotect 和读取它的产物的重验。直接调用缓存与 GOT 只在登记或绑定时
/// 写入，一页的写入次数不超过其上的条目数。
const FOLD_FAULTS: u32 = 64;

impl AddressSpace {
    /// 对 range 覆盖的 guest 可写页去掉宿主写权限。只读页无需监视；协议页和 stub
    /// 投影不属于 guest 代码或数据。
    pub(in crate::runtime) fn watch_code(&mut self, range: Range<u64>) -> io::Result<()> {
        let capacity = self.capacity()?;
        let mut page = range.start & !(Self::PAGE_SIZE - 1);
        while page < range.end && page < capacity {
            if !self.watched.contains(&page)
                && let Some(protection) = self.watchable(page)
            {
                self.guest_protect(page, protection & !libc::PROT_WRITE)?;
                self.watched.insert(page);
            }
            page += Self::PAGE_SIZE;
        }
        self.sync_watched_count();
        Ok(())
    }

    /// 产物折叠 range 内的 guest 数据之前调用：每页须为非协议页，且要么 guest 可写
    /// 且写故障未达预算（去掉宿主写权限进 `watched`），要么为只读页（`PROT_READ` 且无
    /// `PROT_WRITE`，记录进 `folded_readonly`，无需 `mprotect`，由映射编辑负责暂停撤销）。
    pub(in crate::runtime) fn watch_data(&mut self, range: Range<u64>) -> io::Result<bool> {
        if range.is_empty() || range.end > self.capacity()? {
            return Ok(false);
        }
        let first = range.start & !(Self::PAGE_SIZE - 1);
        let foldable = (first..range.end)
            .step_by(Self::PAGE_SIZE as usize)
            .all(|page| {
                self.readable_only(page)
                    || (self.watchable(page).is_some()
                        && self
                            .faults
                            .get(&page)
                            .is_none_or(|&faults| faults < FOLD_FAULTS))
            });
        if foldable {
            let mut page = first;
            while page < range.end {
                if self.readable_only(page) {
                    self.folded_readonly.insert(page);
                } else {
                    self.watch_code(page..page + Self::PAGE_SIZE)?;
                }
                page += Self::PAGE_SIZE;
            }
        }
        Ok(foldable)
    }

    /// 地址所在页受监视时恢复宿主写权限、计入一次写故障并返回 true；否则是 guest
    /// 自身的权限故障。调用方随后撤下该页产物的原生准入。
    pub(in crate::runtime) fn unwatch_code(&mut self, address: u64) -> io::Result<bool> {
        let page = address & !(Self::PAGE_SIZE - 1);
        if !self.watched.remove(&page) {
            return Ok(false);
        }
        *self.faults.entry(page).or_default() += 1;
        if let Some((_, entry)) = self.ledger.as_ref().expect("live ledger").get(page) {
            let protection = entry.protection;
            self.guest_protect(page, protection)?;
        }
        self.sync_watched_count();
        Ok(true)
    }

    /// 映射编辑按区间簿重设了宿主权限：仍可写的监视页重新去写，不再可写的页退出
    /// 监视；与编辑相交的只读折叠页已在暂停下撤下读者，从 `folded_readonly` 移除。
    pub(in crate::runtime) fn rewatch_code(&mut self, range: Range<u64>) -> io::Result<()> {
        let pages: Vec<u64> = self.watched.range(range.clone()).copied().collect();
        for page in pages {
            match self.watchable(page) {
                Some(protection) => self.guest_protect(page, protection & !libc::PROT_WRITE)?,
                None => {
                    self.watched.remove(&page);
                }
            }
        }
        let ro_pages: Vec<u64> = self.folded_readonly.range(range).copied().collect();
        for page in ro_pages {
            self.folded_readonly.remove(&page);
        }
        self.sync_watched_count();
        Ok(())
    }

    /// 整体回收后不再有依赖这些页的产物；恢复全部宿主写权限。
    pub(in crate::runtime) fn unwatch_all(&mut self) -> io::Result<()> {
        for page in std::mem::take(&mut self.watched) {
            if let Some(protection) = self.watchable(page) {
                self.guest_protect(page, protection)?;
            }
        }
        self.folded_readonly.clear();
        self.sync_watched_count();
        Ok(())
    }

    /// 当前去写的来源页与数据页。
    pub(in crate::runtime) fn watched_pages(&self) -> Vec<u64> {
        self.watched.iter().copied().collect()
    }

    /// 与 `range` 相交的去写页；空或逆序区间返回空集。
    pub(in crate::runtime) fn watched_pages_in(&self, range: Range<u64>) -> Vec<u64> {
        if range.start >= range.end {
            return Vec::new();
        }
        let first = range.start & !(Self::PAGE_SIZE - 1);
        self.watched.range(first..range.end).copied().collect()
    }

    /// range 是否有去写的页。
    pub(in crate::runtime) fn watches(&self, range: Range<u64>) -> bool {
        if range.start >= range.end {
            return false;
        }
        let first = range.start & !(Self::PAGE_SIZE - 1);
        self.watched.range(first..range.end).next().is_some()
    }

    /// range 是否有已折叠的只读数据页。
    pub(in crate::runtime) fn has_folded_readonly(&self, range: Range<u64>) -> bool {
        if range.start >= range.end {
            return false;
        }
        let first = range.start & !(Self::PAGE_SIZE - 1);
        self.folded_readonly
            .range(first..range.end)
            .next()
            .is_some()
    }

    fn sync_watched_count(&self) {
        self.watched_count
            .store(self.watched.len(), std::sync::atomic::Ordering::Release);
    }

    /// 非协议只读页（如 Full-RELRO `.got.plt`）：不可写，折叠无需去写保护。
    fn readable_only(&self, page: u64) -> bool {
        self.ledger
            .as_ref()
            .and_then(|ledger| ledger.get(page))
            .is_some_and(|(_, entry)| {
                !entry.protocol
                    && entry.protection & libc::PROT_READ != 0
                    && entry.protection & libc::PROT_WRITE == 0
            })
    }

    /// 来源页须可执行才会被读成代码，因此只按 guest 可写判断。
    fn watchable(&self, page: u64) -> Option<i32> {
        let (_, entry) = self.ledger.as_ref()?.get(page)?;
        (!entry.protocol && entry.protection & libc::PROT_WRITE != 0).then_some(entry.protection)
    }

    fn guest_protect(&mut self, page: u64, protection: i32) -> io::Result<()> {
        self.guest.as_mut().expect("live guest").protect(
            page as usize,
            Self::PAGE_SIZE as usize,
            Self::native_protection(protection),
        )
    }
}
