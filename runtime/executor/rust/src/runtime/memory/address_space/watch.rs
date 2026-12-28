//! 代码与折叠数据的写入发现：guest 可写的来源页与数据页在宿主上去掉写权限，
//! guest 写入以 SEGV_ACCERR（或 16 KiB Soft-MMU `BRK #0x7001`）写故障报告。
//! 只覆盖本地址空间经该 VA 的写入，其它别名与 Sentry 写入由入场字节核对发现。
use super::*;
use crate::soft_mmu::{PTE_EFF_W, PTE_WATCHED};

/// 页上写故障达到这个次数后不再折叠它的数据：频繁写入的页每次写入都要付出一次写
/// 故障、两次 mprotect 和读取它的产物的重验。直接调用缓存与 GOT 只在登记或绑定时
/// 写入，一页的写入次数不超过其上的条目数。
const FOLD_FAULTS: u32 = 64;

impl AddressSpace {
    /// 对 range 覆盖的 guest 可写页去掉宿主写权限。只读页无需监视；协议页和 stub
    /// 投影不属于 guest 代码或数据。
    pub(in crate::runtime) fn watch_code(&mut self, range: Range<u64>) -> io::Result<()> {
        let capacity = self.capacity()?;
        if self.subpage.is_some() {
            let mut affected = BTreeSet::new();
            let mut page = range.start & !(Self::PAGE_SIZE - 1);
            while page < range.end && page < capacity {
                if !self.watched.contains(&page) && self.watchable(page).is_some() {
                    self.watched.insert(page);
                    affected.insert(self.host_page_floor(page));
                }
                page += Self::PAGE_SIZE;
            }
            for host_page in affected {
                let is_m2 = self
                    .subpage
                    .as_ref()
                    .expect("subpage")
                    .non_uniform
                    .get(&host_page)
                    == Some(&HostPageState::MixedDisjoint);
                if is_m2 {
                    // M2 主窗口已是 PROT_NONE，单次原子 PTE 清除 EFF_W 并置 WATCHED，零 syscall。
                    let base_vpn = (host_page >> 12) as usize;
                    for idx in 0..4 {
                        let p = host_page + idx as u64 * Self::PAGE_SIZE;
                        if self.watched.contains(&p) {
                            let subpage = self.subpage.as_mut().expect("subpage");
                            let cur = subpage.table.load(base_vpn + idx);
                            subpage
                                .table
                                .store(base_vpn + idx, (cur & !PTE_EFF_W) | PTE_WATCHED);
                        }
                    }
                } else {
                    self.reconcile_host_page_live(host_page, true)
                        .map_err(io::Error::other)?;
                }
            }
            self.sync_watched_count();
            return Ok(());
        }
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

    /// 供折叠预检：在 16 KiB 宿主上，若目标可折叠数据区间含处于 `Uniform`/`M1` 且尚未监视的可写页，
    /// 返回 `Ok(true)` 以要求调用方退还执行许可并在 `RunControl::suspend()` 下施加写监视。
    pub(in crate::runtime) fn data_needs_watch_suspend(
        &self,
        range: Range<u64>,
    ) -> io::Result<bool> {
        if self.subpage.is_none() || range.is_empty() || range.end > self.capacity()? {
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
        Ok(foldable && self.needs_watch_suspend(range))
    }

    /// 地址所在页受监视时恢复宿主写权限、计入一次写故障并返回 true；否则是 guest
    /// 自身的权限故障。调用方随后撤下该页产物的原生准入。
    pub(in crate::runtime) fn unwatch_code(&mut self, address: u64) -> io::Result<bool> {
        let page = address & !(Self::PAGE_SIZE - 1);
        if !self.watched.remove(&page) {
            return Ok(false);
        }
        *self.faults.entry(page).or_default() += 1;
        if self.subpage.is_some() {
            let host_page = self.host_page_floor(page);
            let is_m2 = self
                .subpage
                .as_ref()
                .expect("subpage")
                .non_uniform
                .get(&host_page)
                == Some(&HostPageState::MixedDisjoint);
            if is_m2 {
                // M2 别名槽已映射 RW，仅原子清 WATCHED 并置 EFF_W（如逻辑可写且驻留），零 syscall。
                let vpn = (page >> 12) as usize;
                let window_base = self.guest.as_ref().expect("live guest").base();
                let subpage = self.subpage.as_mut().expect("subpage");
                let cur = subpage.table.load(vpn);
                let host_va = (cur & crate::soft_mmu::PTE_ALIAS_RESIDENT != 0)
                    .then(|| SubpageTable::translate_host(window_base, page, cur));
                let updated = SubpageTable::make_pte(window_base, vpn, host_va, cur & !PTE_WATCHED);
                subpage.table.store(vpn, updated);
            } else {
                // M1 解除写监视仅可能从 PROT_READ 升格为 RW 或附加可写共享槽，绝不降级旁观子页。
                self.reconcile_host_page_live(host_page, false)
                    .map_err(io::Error::other)?;
            }
            self.sync_watched_count();
            return Ok(true);
        }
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
        if self.subpage.is_some() {
            // 16 KiB 子页模式下 `reconcile_host_page` 已随编辑统一协调 `watched`，这里只清理陈旧项。
            for page in pages {
                if self.watchable(page).is_none() {
                    self.watched.remove(&page);
                }
            }
        } else {
            for page in pages {
                match self.watchable(page) {
                    Some(protection) => self.guest_protect(page, protection & !libc::PROT_WRITE)?,
                    None => {
                        self.watched.remove(&page);
                    }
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
        let watched = std::mem::take(&mut self.watched);
        if self.subpage.is_some() {
            let hosts: BTreeSet<u64> = watched
                .into_iter()
                .map(|page| self.host_page_floor(page))
                .collect();
            for host_page in hosts {
                self.reconcile_host_page_live(host_page, true)
                    .map_err(io::Error::other)?;
            }
        } else {
            for page in watched {
                if let Some(protection) = self.watchable(page) {
                    self.guest_protect(page, protection)?;
                }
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

    /// `address` 所在页处于写监视且主窗口为只读（4 KiB 宿主或 16 KiB `Uniform`/`M1`，非 `M2`）；
    /// 该情形下仅 `DC CIVAC` 会以 `ESR.CM=1, WnR=1` 触发权限故障。
    pub(in crate::runtime) fn watches_non_m2(&self, address: u64) -> bool {
        let page = address & !(Self::PAGE_SIZE - 1);
        if !self.watched.contains(&page) {
            return false;
        }
        let Some(subpage) = self.subpage.as_ref() else {
            return true;
        };
        let host_page = self.host_page_floor(page);
        subpage.non_uniform.get(&host_page) != Some(&HostPageState::MixedDisjoint)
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

    pub(super) fn sync_watched_count(&self) {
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
    pub(super) fn watchable(&self, page: u64) -> Option<i32> {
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
