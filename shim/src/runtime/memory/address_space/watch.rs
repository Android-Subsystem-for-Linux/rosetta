//! 代码写入发现：guest 可写可执行的来源页在宿主上去掉写权限，guest 写入
//! 以 SEGV_ACCERR 写故障报告。Box64 protectDB/unprotectDB 的同一机制；
//! 只覆盖本地址空间经该 VA 的写入，其它别名与 Sentry 写入由入场字节核对发现。
use super::*;

impl AddressSpace {
    /// 对 range 覆盖的 guest 可写可执行页去掉宿主写权限。只读页无需监视；
    /// 协议页和 stub 投影不属于 guest 代码。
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
        Ok(())
    }

    /// 地址所在页受监视时恢复宿主写权限并返回 true；否则是 guest 自身的权限
    /// 故障。调用方随后撤下该页产物的原生准入。
    pub(in crate::runtime) fn unwatch_code(&mut self, address: u64) -> io::Result<bool> {
        let page = address & !(Self::PAGE_SIZE - 1);
        if !self.watched.remove(&page) {
            return Ok(false);
        }
        if let Some((_, entry)) = self.ledger.as_ref().expect("live ledger").get(page) {
            let protection = entry.protection;
            self.guest_protect(page, protection)?;
        }
        Ok(true)
    }

    /// 映射编辑按区间簿重设了宿主权限：仍可写可执行的监视页重新去写，
    /// 不再可写或可执行的页退出监视。
    pub(in crate::runtime) fn rewatch_code(&mut self, range: Range<u64>) -> io::Result<()> {
        let pages: Vec<u64> = self.watched.range(range).copied().collect();
        for page in pages {
            match self.watchable(page) {
                Some(protection) => self.guest_protect(page, protection & !libc::PROT_WRITE)?,
                None => {
                    self.watched.remove(&page);
                }
            }
        }
        Ok(())
    }

    /// 整体回收后不再有依赖这些页的产物；恢复全部宿主写权限。
    pub(in crate::runtime) fn unwatch_all(&mut self) -> io::Result<()> {
        for page in std::mem::take(&mut self.watched) {
            if let Some(protection) = self.watchable(page) {
                self.guest_protect(page, protection)?;
            }
        }
        Ok(())
    }

    /// 当前去写的来源页。
    pub(in crate::runtime) fn watched_pages(&self) -> Vec<u64> {
        self.watched.iter().copied().collect()
    }

    fn watchable(&self, page: u64) -> Option<i32> {
        let (_, entry) = self.ledger.as_ref()?.get(page)?;
        let required = libc::PROT_WRITE | libc::PROT_EXEC;
        (!entry.protocol && entry.protection & required == required).then_some(entry.protection)
    }

    fn guest_protect(&mut self, page: u64, protection: i32) -> io::Result<()> {
        self.guest.as_mut().expect("live guest").protect(
            page as usize,
            Self::PAGE_SIZE as usize,
            Self::native_protection(protection),
        )
    }
}
