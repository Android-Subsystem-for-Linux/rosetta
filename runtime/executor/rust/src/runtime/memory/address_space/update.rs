use super::*;
use crate::runtime::memory::{FixedError, alias_pool::AliasAllocError};
use asl_abi_shim::ExecutionBridgeCache;
use std::{mem::ManuallyDrop, os::fd::AsFd};

impl AddressSpace {
    pub(super) fn finish_fixed(
        &mut self,
        stub: bool,
        offset: usize,
        length: usize,
        logical: Range<u64>,
        mut owner: ManuallyDrop<Reservation>,
        result: Result<(), FixedError>,
    ) -> Result<(), MappingError> {
        match result {
            Ok(()) => {
                *self.slot(stub) = Some(ManuallyDrop::into_inner(owner));
                Ok(())
            }
            Err(FixedError::BeforeUpdate(error)) => {
                *self.slot(stub) = Some(ManuallyDrop::into_inner(owner));
                Err(MappingError::System(error))
            }
            Err(FixedError::NativeUpdate(original)) => match owner.reacquire(offset, length) {
                Ok(()) => {
                    *self.slot(stub) = Some(ManuallyDrop::into_inner(owner));
                    self.ledger
                        .as_mut()
                        .expect("live ledger")
                        .remove(logical)
                        .map_err(Self::ledger_error)?;
                    Err(MappingError::System(original))
                }
                Err(recovery) => {
                    // ManuallyDrop 在记录错误之前已禁止整区析构，不解除未知页。
                    self.ledger = None;
                    Err(MappingError::Unusable { original, recovery })
                }
            },
        }
    }

    /// 应用既定 stub mmap 参数；FD id 从现有资源表解析，返回逻辑地址。
    ///
    /// # Safety
    /// 调用方负责执行/源码/共享视图同步；Unusable 后必须停止本地址空间，
    /// 不能把原先取得的原生地址交给下一次执行。
    pub unsafe fn map(&mut self, arguments: [u64; 6]) -> Result<u64, MappingError> {
        // SAFETY: 独立调用方独占地址空间，等价于已排空并发执行者。
        unsafe { self.map_with_suspend(arguments, true) }
    }

    pub(super) unsafe fn map_with_suspend(
        &mut self,
        arguments: [u64; 6],
        suspended: bool,
    ) -> Result<u64, MappingError> {
        let [start, length, protection, flags, fd, offset] = arguments;
        let range = Self::range(start, length)?;
        let (stub, relative) = self.select(start, length)?;
        self.ensure_not_protocol(range.clone())?;
        let protection =
            i32::try_from(protection).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        let flags = i32::try_from(flags).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        if protection & !(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
        }
        let resource = if flags & libc::MAP_ANONYMOUS != 0 {
            None
        } else {
            Some(self.files.get(fd)?)
        };
        if let Some(resource) = &resource {
            if resource.path_only() {
                return Err(io::Error::from_raw_os_error(libc::EBADF).into());
            }
            if !resource.readable() {
                return Err(io::Error::from_raw_os_error(libc::EACCES).into());
            }
            if flags & libc::MAP_SHARED != 0
                && protection & libc::PROT_WRITE != 0
                && !resource.writable()
            {
                return Err(io::Error::from_raw_os_error(libc::EACCES).into());
            }
            offset
                .checked_add(length)
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        }
        let execution = resource
            .as_ref()
            .and_then(|resource| resource.execution())
            .map(|image| image.config);
        if let Some(config) = execution {
            // 一个地址空间只有一组 x64 编译条件；直接调用缓存与原生代码位图均经窗口访问。
            let capacity = self.capacity()?;
            let effective_limit = Self::effective_native_code_va_limit(&config, capacity);
            let bitmap_bytes = effective_limit.div_ceil(1 << 15);
            if self
                .execution
                .as_deref()
                .is_some_and(|current| *current != config)
                || config.bridge_cache != 0
                    && config
                        .bridge_cache
                        .checked_add(size_of::<ExecutionBridgeCache>() as u64)
                        .is_none_or(|end| end > capacity)
                || config.native_code_bitmap != 0
                    && config
                        .native_code_bitmap
                        .checked_add(bitmap_bytes)
                        .is_none_or(|end| end > capacity)
            {
                return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
            }
        }
        let private_dirty = (flags & libc::MAP_PRIVATE != 0)
            && (resource.is_none() || protection & libc::PROT_WRITE != 0);
        let entry = Entry {
            end: range.end,
            offset: if resource.is_some() { offset } else { 0 },
            protection,
            protocol: false,
            flags,
            private_dirty,
            resource,
        };
        if !stub && self.subpage.is_some() {
            return self.map_guest_subpage(start, length, entry, execution, suspended);
        }
        if stub
            && (!start.is_multiple_of(self.host_page_size)
                || !length.is_multiple_of(self.host_page_size)
                || (entry.resource.is_some() && !entry.offset.is_multiple_of(self.host_page_size)))
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
        }
        let length =
            usize::try_from(length).map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let mut owner = ManuallyDrop::new(self.slot(stub).take().expect("selected live owner"));
        // SAFETY: 遵循地址空间同步契约。
        let result = unsafe {
            owner.replace(
                relative,
                length,
                Self::native_protection(protection),
                flags,
                entry
                    .resource
                    .as_ref()
                    .map(|resource| resource.file().as_fd()),
                offset,
            )
        };
        self.finish_fixed(stub, relative, length, range, owner, result)?;
        self.ledger
            .as_mut()
            .expect("restored ledger")
            .replace(start, entry)
            .map_err(Self::ledger_error)?;
        if let Some(config) = execution {
            self.execution = Some(Box::new(config));
        }
        Ok(start)
    }

    fn map_guest_subpage(
        &mut self,
        start: u64,
        length: u64,
        entry: Entry,
        execution: Option<asl_abi_shim::ExecutionConfig>,
        suspended: bool,
    ) -> Result<u64, MappingError> {
        let h_size = self.host_page_size;
        let range = start..start + length;
        let start_vpn = (start >> 12) as usize;
        let end_vpn = (range.end >> 12) as usize;
        // 16 KiB 对齐整段 Uniform 快速路径：单次 `guest.replace` 完成整段映射。
        let uniform_fast = start.is_multiple_of(h_size)
            && length.is_multiple_of(h_size)
            && (entry.resource.is_none() || entry.offset.is_multiple_of(h_size));
        if uniform_fast {
            let len_usize = usize::try_from(length)
                .map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
            let old_vpns = self.mapped_vpns_in(range.clone());
            if !old_vpns.is_empty() {
                let subpage = self.subpage.as_mut().expect("subpage");
                subpage
                    .pool
                    .detach_vpns(old_vpns, suspended)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
            }
            let mut owner = ManuallyDrop::new(self.guest.take().expect("live guest"));
            // SAFETY: 整段按宿主页对齐，无跨页兄弟子页。
            let result = unsafe {
                owner.replace(
                    start as usize,
                    len_usize,
                    Self::native_protection(entry.protection),
                    entry.flags,
                    entry.resource.as_ref().map(|r| r.file().as_fd()),
                    entry.offset,
                )
            };
            if let Err(err) = self.finish_fixed(
                false,
                start as usize,
                len_usize,
                range.clone(),
                owner,
                result,
            ) {
                if let Some(subpage) = self.subpage.as_mut() {
                    let keys: Vec<u64> = subpage
                        .non_uniform
                        .range(range.clone())
                        .map(|(&h, _)| h)
                        .collect();
                    for h in keys {
                        subpage.non_uniform.remove(&h);
                        let base_vpn = (h >> 12) as usize;
                        for vpn in base_vpn..base_vpn + 4 {
                            subpage.table.store(vpn, 0);
                        }
                    }
                }
                return Err(err);
            }
            self.watched.retain(|page| !range.contains(page));
            self.folded_readonly.retain(|page| !range.contains(page));
            self.sync_watched_count();
            // Uniform 快速路径遵循 `PTE == 0` 零脏页契约：仅回清先前处于 M1/M2 的非均匀宿主页，
            // 大段新建 Uniform 映射零接触 624 MiB 平坦 PTE 表。
            let subpage = self.subpage.as_mut().expect("subpage");
            let keys: Vec<u64> = subpage.non_uniform.range(range).map(|(&h, _)| h).collect();
            for h in keys {
                subpage.non_uniform.remove(&h);
                let base_vpn = (h >> 12) as usize;
                for vpn in base_vpn..base_vpn + 4 {
                    subpage.table.store(vpn, 0);
                }
            }
            self.ledger
                .as_mut()
                .expect("live ledger")
                .replace(start, entry)
                .map_err(Self::ledger_error)?;
            if let Some(config) = execution {
                self.execution = Some(Box::new(config));
            }
            return Ok(start);
        }

        // 通用子页路径：对大段非对齐可共享文件映射预建合并扩展区，降低内核 VMA 压力。
        if !entry.private_dirty
            && entry.protection & (libc::PROT_READ | libc::PROT_WRITE) != 0
            && let Some(resource) = entry.resource.as_ref()
        {
            let shared = entry.flags & libc::MAP_SHARED != 0;
            let writable =
                shared && (entry.protection & libc::PROT_WRITE != 0) && resource.writable();
            let off_lo = entry.offset & !(h_size - 1);
            let off_hi = self.host_page_ceil(entry.offset + length);
            if let Ok(count) = u32::try_from((off_hi - off_lo) / h_size)
                && count > 0
            {
                let subpage = self.subpage.as_mut().expect("subpage");
                match subpage
                    .pool
                    .ensure_shared_extent(resource, writable, shared, off_lo, count)
                {
                    Ok(()) => {}
                    Err(AliasAllocError::NeedsEviction) if suspended => {
                        let _ = subpage.pool.evict_cold(&mut subpage.table);
                        let _ = subpage
                            .pool
                            .ensure_shared_extent(resource, writable, shared, off_lo, count);
                    }
                    Err(AliasAllocError::NeedsEviction) => {}
                    Err(error) => return Err(Self::map_alias_error_on(&mut self.ledger, error)),
                }
            }
        }

        let h_lo = self.host_page_floor(start);
        let h_hi = self.host_page_ceil(range.end);
        let mut prev_states = Vec::new();
        let mut h = h_lo;
        while h < h_hi {
            prev_states.push((h, self.prev_host_state_from_ledger(h)));
            h += h_size;
        }
        let old_vpns = self.mapped_vpns_in(range.clone());
        let replaced_vpns: Vec<usize> = (start_vpn..end_vpn).collect();
        if !old_vpns.is_empty() {
            let subpage = self.subpage.as_mut().expect("subpage");
            subpage
                .pool
                .detach_vpns(old_vpns, suspended)
                .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
        }
        self.watched.retain(|page| !range.contains(page));
        self.folded_readonly.retain(|page| !range.contains(page));
        self.sync_watched_count();
        self.ledger
            .as_mut()
            .expect("live ledger")
            .replace(start, entry)
            .map_err(Self::ledger_error)?;

        for (idx, &(h, prev)) in prev_states.iter().enumerate() {
            if let Err(err) = self.reconcile_host_page(h, prev, suspended, true, &replaced_vpns) {
                // 若主窗口更新失败且恢复为 `PROT_NONE`，剔除失败的目标子区间并把 `h_lo..=h` 全部重协调。
                if matches!(err, MappingError::System(_)) && self.ledger.is_some() {
                    let rollback_prev: Vec<(u64, reconcile::PrevHostState)> = prev_states[..=idx]
                        .iter()
                        .map(|&(rh, _)| (rh, self.prev_host_state_from_ledger(rh)))
                        .collect();
                    let _ = self
                        .ledger
                        .as_mut()
                        .expect("live ledger")
                        .remove(range.clone());
                    for (rh, rprev) in rollback_prev {
                        let _ = self.reconcile_host_page(rh, rprev, suspended, false, &[]);
                    }
                }
                if let Some(subpage) = self.subpage.as_mut() {
                    let _ = subpage.pool.prune_unused_shared(suspended);
                }
                return Err(err);
            }
        }
        if let Some(subpage) = self.subpage.as_mut() {
            subpage
                .pool
                .prune_unused_shared(suspended)
                .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
        }
        if let Some(config) = execution {
            self.execution = Some(Box::new(config));
        }
        Ok(start)
    }

    pub(super) fn mapped_vpns_in(&self, range: Range<u64>) -> Vec<usize> {
        let mut vpns = Vec::new();
        for (lo, entry) in self
            .ledger
            .as_ref()
            .expect("live ledger")
            .overlapping(range.clone())
        {
            let s = lo.max(range.start);
            let e = entry.end.min(range.end);
            vpns.extend(((s >> 12) as usize)..((e >> 12) as usize));
        }
        vpns
    }

    /// `ProtectIfMapped` 语义（对应 Sentry `SYS_mprotect`）：
    /// 1. 对每个与目标范围重叠的已映射段按交集收窄（`effective = entry.protection & protection`），
    ///    绝不新增任何原区间簿缺失的权限位（兼容 gVisor 懒提权如 `RW -> RWX` 后再降权 `RWX -> RX`
    ///    或 `fork` CoW 时，执行端区间簿仍持有更严子集的情形）：
    ///    - `effective == entry.protection`：已足够严格，跳过；
    ///    - `effective == 0`：与目标权限无交集，解除该子段映射（恢复 `PROT_NONE` 预留并移出 `Ledger`）；
    ///    - 否则原地收窄至 `effective`；
    /// 2. `protection == 0`（`PROT_NONE`）或未知位返回 `EINVAL`（`PROT_NONE` 须走 `SYS_munmap`）；
    /// 3. 静默跳过 `Ledger` 中的未映射空洞，不返回 `ENOMEM`；
    /// 4. 保留 `PROT_EXEC` 于区间簿，宿主 `mprotect` 仍剥离 `PROT_EXEC`。
    ///
    /// 命中协议页先于权限与空洞校验返回 `EBUSY`。
    ///
    /// # Safety
    /// 与 map 的执行/视图同步要求相同。未能确定实际权限时使本地址空间不可用，
    /// 调用方必须停止执行；连续预留的所有者仍可安全析构。
    pub unsafe fn protect(
        &mut self,
        start: u64,
        length: u64,
        protection: i32,
    ) -> Result<(), MappingError> {
        // SAFETY: 独立调用方独占地址空间，等价于已排空并发执行者。
        unsafe { self.protect_with_suspend(start, length, protection, true) }
    }

    pub(super) unsafe fn protect_with_suspend(
        &mut self,
        start: u64,
        length: u64,
        protection: i32,
        suspended: bool,
    ) -> Result<(), MappingError> {
        let range = Self::range(start, length)?;
        let (is_stub, _) = self.select(start, length)?;
        self.ensure_not_protocol(range.clone())?;
        if protection == 0
            || protection & !(libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
        }
        let entries = self
            .ledger
            .as_ref()
            .expect("live ledger")
            .overlapping(range.clone());
        if !is_stub && self.subpage.is_some() {
            return self.protect_guest_subpage(range, entries, protection, suspended);
        }
        if is_stub
            && (!start.is_multiple_of(self.host_page_size)
                || !length.is_multiple_of(self.host_page_size))
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL).into());
        }
        for (lo, entry) in entries {
            let seg_start = lo.max(range.start);
            let seg_end = entry.end.min(range.end);
            let effective = entry.protection & protection;
            if effective == entry.protection {
                continue;
            }
            let (stub, relative) = self.select(seg_start, seg_end - seg_start)?;
            let seg_len = (seg_end - seg_start) as usize;
            if effective == 0 {
                let mut owner = ManuallyDrop::new(self.slot(stub).take().expect("live owner"));
                // SAFETY: 遵循地址空间同步契约；与 `unmap_with_suspend` 相同，重置为 `PROT_NONE` 预留。
                let result = unsafe { owner.reset(relative, seg_len) };
                self.finish_fixed(stub, relative, seg_len, seg_start..seg_end, owner, result)?;
                self.ledger
                    .as_mut()
                    .expect("restored ledger")
                    .remove(seg_start..seg_end)
                    .map_err(Self::ledger_error)?;
                self.faults
                    .retain(|page, _| !(seg_start..seg_end).contains(page));
                self.watched
                    .retain(|page| !(seg_start..seg_end).contains(page));
                self.folded_readonly
                    .retain(|page| !(seg_start..seg_end).contains(page));
                continue;
            }
            if let Err(original) = self.slot(stub).as_mut().expect("live owner").protect(
                relative,
                seg_len,
                Self::native_protection(effective),
            ) {
                self.ledger = None;
                return Err(MappingError::Unusable {
                    original,
                    recovery: io::Error::other("native protection may be partially changed"),
                });
            }
            if effective & libc::PROT_WRITE == 0 {
                self.watched
                    .retain(|page| !(seg_start..seg_end).contains(page));
            }
            self.ledger
                .as_mut()
                .expect("live ledger")
                .protect(seg_start..seg_end, effective)
                .map_err(Self::ledger_error)?;
        }
        self.sync_watched_count();
        Ok(())
    }

    fn protect_guest_subpage(
        &mut self,
        range: Range<u64>,
        entries: Vec<(u64, Entry)>,
        protection: i32,
        suspended: bool,
    ) -> Result<(), MappingError> {
        let h_size = self.host_page_size;
        let mut affected: BTreeMap<u64, reconcile::PrevHostState> = BTreeMap::new();
        for (lo, entry) in entries {
            let seg_start = lo.max(range.start);
            let seg_end = entry.end.min(range.end);
            let effective = entry.protection & protection;
            if effective == entry.protection {
                continue;
            }
            let mut h = self.host_page_floor(seg_start);
            let h_end = self.host_page_ceil(seg_end);
            while h < h_end {
                affected
                    .entry(h)
                    .or_insert_with(|| self.prev_host_state_from_ledger(h));
                h += h_size;
            }
            if effective == 0 {
                self.ledger
                    .as_mut()
                    .expect("live ledger")
                    .remove(seg_start..seg_end)
                    .map_err(Self::ledger_error)?;
                self.faults
                    .retain(|page, _| !(seg_start..seg_end).contains(page));
                self.watched
                    .retain(|page| !(seg_start..seg_end).contains(page));
                self.folded_readonly
                    .retain(|page| !(seg_start..seg_end).contains(page));
            } else {
                if effective & libc::PROT_WRITE == 0 {
                    self.watched
                        .retain(|page| !(seg_start..seg_end).contains(page));
                }
                self.ledger
                    .as_mut()
                    .expect("live ledger")
                    .protect(seg_start..seg_end, effective)
                    .map_err(Self::ledger_error)?;
            }
        }
        self.sync_watched_count();
        for (h, prev) in affected {
            self.reconcile_host_page(h, prev, suspended, false, &[])?;
        }
        Ok(())
    }
}
