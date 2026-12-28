use super::*;

impl AddressSpace {
    pub(super) fn range(start: u64, length: u64) -> io::Result<Range<u64>> {
        if length == 0
            || !start.is_multiple_of(Self::PAGE_SIZE)
            || !length.is_multiple_of(Self::PAGE_SIZE)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        Ok(start
            ..start
                .checked_add(length)
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?)
    }

    /// 只转换几何，不创建 Rust 字节引用，也不证明逻辑访问权限。
    pub fn host_address(&self, start: u64, length: u64) -> io::Result<u64> {
        let (stub, offset) = self.select(start, length)?;
        let owner = if stub { &self.stub } else { &self.guest };
        Ok(owner.as_ref().expect("selected live reservation").base() + offset as u64)
    }

    pub(super) fn select(&self, start: u64, length: u64) -> io::Result<(bool, usize)> {
        self.live()?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        if length == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        if end <= self.capacity()? {
            return Ok((false, start as usize));
        }
        let stub_end = self.stub_start + self.stub.as_ref().expect("live stub").capacity() as u64;
        if start >= self.stub_start && end <= stub_end {
            return Ok((true, (start - self.stub_start) as usize));
        }
        Err(io::Error::from_raw_os_error(libc::ENOMEM))
    }

    pub(super) fn slot(&mut self, stub: bool) -> &mut Option<Reservation> {
        if stub {
            &mut self.stub
        } else {
            &mut self.guest
        }
    }

    /// 上游全空间清扫先与两个实际逻辑投影相交，不能传给宿主直接 munmap。
    ///
    /// # Safety
    /// 调用方负责停止/同步依赖这些映射的执行和协议视图。返回 Unusable 后
    /// 不得继续执行；已经放弃的区域不会再参与总范围析构。
    pub unsafe fn unmap(&mut self, start: u64, length: u64) -> Result<(), MappingError> {
        // SAFETY: 独立调用方独占地址空间，等价于已排空并发执行者。
        unsafe { self.unmap_with_suspend(start, length, true) }
    }

    pub(super) unsafe fn unmap_with_suspend(
        &mut self,
        start: u64,
        length: u64,
        suspended: bool,
    ) -> Result<(), MappingError> {
        self.live()?;
        let range = Self::range(start, length)?;
        let capacity = self.capacity()?;
        let spans = [
            (false, 0..capacity),
            (
                true,
                self.stub_start
                    ..self.stub_start + self.stub.as_ref().expect("live stub").capacity() as u64,
            ),
        ];
        // 两个实际投影先全部预检，命中协议页优先于 stub 对齐报 EBUSY，
        // 不能清完 guest 后才发现后半命中协议页或 stub 未按宿主页对齐。
        for &(stub, ref span) in &spans {
            let lo = range.start.max(span.start);
            let hi = range.end.min(span.end);
            self.ensure_not_protocol(lo..hi)?;
            if stub
                && lo < hi
                && (!lo.is_multiple_of(self.host_page_size)
                    || !(hi - lo).is_multiple_of(self.host_page_size))
            {
                return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
            }
        }
        for (stub, span) in spans {
            let lo = range.start.max(span.start);
            let hi = range.end.min(span.end);
            if lo >= hi {
                continue;
            }
            if !stub && self.subpage.is_some() {
                self.unmap_guest_subpage(lo..hi, capacity, suspended)?;
                continue;
            }
            let offset = (lo - span.start) as usize;
            let length = (hi - lo) as usize;
            let mut owner =
                std::mem::ManuallyDrop::new(self.slot(stub).take().expect("live owner"));
            // SAFETY: 遵循地址空间同步契约。
            let result = unsafe { owner.reset(offset, length) };
            self.finish_fixed(stub, offset, length, lo..hi, owner, result)?;
            self.ledger
                .as_mut()
                .expect("restored ledger")
                .remove(lo..hi)
                .map_err(Self::ledger_error)?;
        }
        self.faults.retain(|page, _| !range.contains(page));
        self.watched.retain(|page| !range.contains(page));
        self.folded_readonly.retain(|page| !range.contains(page));
        self.sync_watched_count();
        if range.start == 0 && range.end >= capacity {
            self.execution = None;
        }
        Ok(())
    }

    fn unmap_guest_subpage(
        &mut self,
        range: Range<u64>,
        capacity: u64,
        suspended: bool,
    ) -> Result<(), MappingError> {
        // 整窗清扫：O(1) 重置主窗口与平坦 PTE 表，O(active_extents) 清空 AliasPool。
        if range.start == 0 && range.end >= capacity {
            self.guest_reset_host_range(0, capacity as usize)?;
            let subpage = self.subpage.as_mut().expect("subpage");
            subpage.table.clear_all()?;
            subpage
                .pool
                .clear_all()
                .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
            subpage.non_uniform.clear();
            self.ledger
                .as_mut()
                .expect("live ledger")
                .remove(0..capacity)
                .map_err(Self::ledger_error)?;
            return Ok(());
        }
        // 局部解除映射：严格 O(mapped)，只遍历与 `Ledger` 实际相交的已映射宿主页。
        let overlapping = self
            .ledger
            .as_ref()
            .expect("live ledger")
            .overlapping(range.clone());
        if overlapping.is_empty() {
            return Ok(());
        }
        let h_size = self.host_page_size;
        let mut affected_hosts = BTreeSet::new();
        for (lo, entry) in overlapping {
            let s = lo.max(range.start);
            let e = entry.end.min(range.end);
            let mut h = self.host_page_floor(s);
            let h_end = self.host_page_ceil(e);
            while h < h_end {
                affected_hosts.insert(h);
                h += h_size;
            }
        }
        let prev_hosts: Vec<(u64, reconcile::PrevHostState)> = affected_hosts
            .into_iter()
            .map(|h| (h, self.prev_host_state_from_ledger(h)))
            .collect();
        self.ledger
            .as_mut()
            .expect("live ledger")
            .remove(range.clone())
            .map_err(Self::ledger_error)?;
        self.watched.retain(|page| !range.contains(page));
        // 含存活兄弟的边界页交给 `reconcile_host_page` 保留旧硬件态并抢救私有兄弟；
        // 纯空宿主页批量清理槽与 PTE，再合并连续 `guest.reset`。
        let mut empty_hosts = Vec::new();
        let mut empty_vpns = Vec::new();
        let mut clear_pte_vpns = Vec::new();
        for (h, prev) in prev_hosts {
            let has_survivor = !self
                .ledger
                .as_ref()
                .expect("live ledger")
                .overlapping(h..h + h_size)
                .is_empty();
            if has_survivor {
                self.reconcile_host_page(h, prev, suspended, false, &[])?;
            } else {
                let base_vpn = (h >> 12) as usize;
                empty_vpns.extend(base_vpn..base_vpn + 4);
                let prev_non_uniform = self
                    .subpage
                    .as_mut()
                    .expect("subpage")
                    .non_uniform
                    .remove(&h);
                if prev_non_uniform.is_some() {
                    clear_pte_vpns.extend(base_vpn..base_vpn + 4);
                }
                if prev_non_uniform != Some(HostPageState::MixedDisjoint) {
                    empty_hosts.push(h);
                }
            }
        }
        if !empty_vpns.is_empty() {
            let subpage = self.subpage.as_mut().expect("subpage");
            subpage
                .pool
                .detach_vpns(empty_vpns, suspended)
                .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
            for vpn in clear_pte_vpns {
                subpage.table.store(vpn, 0);
            }
        }
        let mut idx = 0;
        while idx < empty_hosts.len() {
            let run_start = empty_hosts[idx];
            let mut run_len = h_size;
            idx += 1;
            while idx < empty_hosts.len() && empty_hosts[idx] == run_start + run_len {
                run_len += h_size;
                idx += 1;
            }
            self.guest_reset_host_range(run_start, run_len as usize)?;
        }
        Ok(())
    }
}
