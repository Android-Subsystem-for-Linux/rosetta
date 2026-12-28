//! 16 KiB 宿主并发预暂停判定、按需别名槽驻留（`ensure_alias_resident`）与主窗口底层更新原语。
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum AliasResolution {
    Unmapped,
    PermissionDenied,
    WatchedWrite(u64),
    NeedsEviction,
    Resident(u64),
}

impl AddressSpace {
    /// 16 KiB 宿主并发安全预暂停判定：除常规代码影响外，凡可能降级 `Uniform`/`M1` 同宿主页
    /// 旁观子页（防止 `interwork*.S` 失守崩溃）、释放/替换现有 `AliasPool` 槽或触发别名池淘汰
    /// 的映射编辑，均须在 `RunControl::suspend()` 下执行。
    pub(in crate::runtime) fn edit_requires_pre_suspend(
        &self,
        number: libc::c_long,
        args: [u64; 6],
    ) -> bool {
        if self.edit_affects_code(args[0], args[1]) {
            return true;
        }
        let Some(subpage) = self.subpage.as_ref() else {
            return false;
        };
        let Ok((guest, ledger)) = self.live_parts() else {
            return true;
        };
        let capacity = guest.capacity() as u64;
        let Some(end) = args[0].checked_add(args[1]) else {
            return true;
        };
        if args[1] == 0 || end > capacity {
            return true;
        }
        let h_size = self.host_page_size;
        let h_lo = self.host_page_floor(args[0]);
        let h_hi = self.host_page_ceil(end).min(capacity);
        let any_non_uniform = subpage.non_uniform.range(h_lo..h_hi).next().is_some();
        let aligned = args[0].is_multiple_of(h_size) && args[1].is_multiple_of(h_size);
        match number {
            libc::SYS_munmap | libc::SYS_mprotect => any_non_uniform || !aligned,
            libc::SYS_mmap => {
                let host_pages = ((h_hi - h_lo) / h_size) as usize;
                if subpage.pool.is_near_capacity(host_pages.min(256) + 4) {
                    return true;
                }
                let overlapping_range = !ledger.overlapping(args[0]..end).is_empty();
                let overlapping_host = !ledger.overlapping(h_lo..h_hi).is_empty();
                if !overlapping_host {
                    return false;
                }
                if any_non_uniform {
                    // 仅向既有 M2 空洞填页且不覆盖任何既有子页时无需暂停。
                    let all_m2 = (h_lo..h_hi).step_by(h_size as usize).all(|h| {
                        subpage.non_uniform.get(&h) == Some(&HostPageState::MixedDisjoint)
                    });
                    return !(all_m2 && !overlapping_range);
                }
                // 与已有 Uniform 页重叠：仅当整页替换且新映射也为 Uniform 对齐时可无暂停覆盖。
                let flags = args[3] as i32;
                let file_aligned =
                    (flags & libc::MAP_ANONYMOUS != 0) || args[5].is_multiple_of(h_size);
                !(aligned && file_aligned)
            }
            _ => false,
        }
    }

    /// 供 `watch_code` / `watch_data` 预检：在 16 KiB 宿主上，凡范围含尚未监视的可写页（含
    /// `Uniform`、`M1` 与 `M2`），均须先在 `RunControl::suspend()` 下排空在途写者再清除写权限。
    pub(in crate::runtime) fn needs_watch_suspend(&self, range: Range<u64>) -> bool {
        if self.subpage.is_none() {
            return false;
        }
        let Ok(capacity) = self.capacity() else {
            return false;
        };
        let mut page = range.start & !(Self::PAGE_SIZE - 1);
        while page < range.end && page < capacity {
            if !self.watched.contains(&page) && self.watchable(page).is_some() {
                return true;
            }
            page += Self::PAGE_SIZE;
        }
        false
    }

    /// 在 `RunControl::suspend()` 下排空隔离槽并按需淘汰冷 25% 可淘汰别名槽。
    pub(in crate::runtime) fn evict_alias_pool_cold(&mut self) -> Result<usize, MappingError> {
        let Some(subpage) = self.subpage.as_mut() else {
            return Ok(0);
        };
        subpage
            .pool
            .evict_cold(&mut subpage.table)
            .map_err(|error| Self::map_alias_error_on(&mut self.ledger, error))
    }

    /// 检查 `guest_addr` 所在 4 KiB 常规文件映射是否越过文件末尾 4 KiB 页（应向客体交付 `SIGBUS`）。
    pub(in crate::runtime) fn backing_eof_bus(&self, guest_addr: u64) -> bool {
        let Ok((_, ledger)) = self.live_parts() else {
            return false;
        };
        let Some((lo, entry)) = ledger.get(guest_addr) else {
            return false;
        };
        let Some(resource) = entry.resource.as_ref() else {
            return false;
        };
        let Ok(stat) = rustix::fs::fstat(resource.file()) else {
            return false;
        };
        if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return false;
        }
        let file_size = u64::try_from(stat.st_size).unwrap_or(0);
        let file_off = entry.offset + (guest_addr - lo);
        let eof_4k = file_size.next_multiple_of(Self::PAGE_SIZE);
        file_off >= eof_4k
    }

    /// 按需将 `guest_addr` 所在 4 KiB 子页解析为可用宿主地址（供 Soft-MMU 慢路径 `BRK`、
    /// `AliasRetry` 与 `Gate` 驱逐重试调用）。`cache_op == true` 用于 `DC CIVAC`（不解除写监视）。
    pub(in crate::runtime) fn ensure_alias_resident(
        &mut self,
        guest_addr: u64,
        write: bool,
        cache_op: bool,
        suspended: bool,
    ) -> Result<AliasResolution, MappingError> {
        self.live()?;
        let capacity = self.capacity()?;
        if guest_addr >= capacity {
            return Ok(AliasResolution::Unmapped);
        }
        let page = guest_addr & !(Self::PAGE_SIZE - 1);
        let offset_in_page = guest_addr & (Self::PAGE_SIZE - 1);
        let vpn = (page >> 12) as usize;
        let Some((lo, entry)) = self
            .ledger
            .as_ref()
            .expect("live ledger")
            .get(page)
            .map(|(lo, entry)| (lo, entry.clone()))
        else {
            return Ok(AliasResolution::Unmapped);
        };
        let required = if write {
            libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        if entry.protection & required == 0 {
            return Ok(AliasResolution::PermissionDenied);
        }
        let watched = self.watched.contains(&page);
        if write && watched && !cache_op {
            return Ok(AliasResolution::WatchedWrite(page));
        }
        let window_base = self.guest.as_ref().expect("live guest").base();
        let Some(subpage) = self.subpage.as_mut() else {
            return Ok(AliasResolution::Resident(window_base + guest_addr));
        };
        let pte = subpage.table.load(vpn);
        let host_page = self.host_page_floor(page);
        let h_size = self.host_page_size;
        let file_off = entry.offset + (page - lo);

        // `DC CIVAC` 落在 `LOGICAL_W && WATCHED` 页：绝不解除写监视，直接返回可写宿主别名。
        if cache_op && write && watched {
            return self.resolve_watched_cache_write(
                guest_addr, page, vpn, host_page, file_off, &entry, suspended,
            );
        }

        if pte == 0 {
            return Ok(AliasResolution::Resident(window_base + guest_addr));
        }
        if pte & PTE_ALIAS_RESIDENT != 0 {
            return Ok(AliasResolution::Resident(SubpageTable::translate_host(
                window_base,
                guest_addr,
                pte,
            )));
        }
        // 被淘汰的可共享后备槽：按需重新绑定并发布 PTE。
        let Some(resource) = entry.resource.as_ref() else {
            return Err(io::Error::other("anonymous subpage missing resident alias").into());
        };
        let shared = entry.flags & libc::MAP_SHARED != 0;
        let writable = shared && (entry.protection & libc::PROT_WRITE != 0) && resource.writable();
        let key = AliasKey {
            resource_id: resource.id(),
            host_off_16k: file_off & !(h_size - 1),
            writable,
            shared,
        };
        let sub_off = file_off & (h_size - 1);
        let Some(alias_va) =
            self.attach_shared_with_eviction(vpn, key, resource, sub_off, suspended)?
        else {
            return Ok(AliasResolution::NeedsEviction);
        };
        let flags = PTE_MAPPED
            | SubpageTable::logical_flags(entry.protection)
            | if watched { PTE_WATCHED } else { 0 }
            | PTE_ALIAS_RESIDENT
            | PTE_NON_UNIFORM;
        let updated = SubpageTable::make_pte(window_base, vpn, Some(alias_va), flags);
        self.subpage
            .as_mut()
            .expect("subpage")
            .table
            .store(vpn, updated);
        Ok(AliasResolution::Resident(alias_va + offset_in_page))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper carries resolved page geometry for DC CIVAC watched alias lookup"
    )]
    fn resolve_watched_cache_write(
        &mut self,
        guest_addr: u64,
        page: u64,
        vpn: usize,
        host_page: u64,
        file_off: u64,
        entry: &Entry,
        suspended: bool,
    ) -> Result<AliasResolution, MappingError> {
        let window_base = self.guest.as_ref().expect("live guest").base();
        let offset_in_page = guest_addr - page;
        let h_size = self.host_page_size;
        let (state, pte) = {
            let subpage = self.subpage.as_ref().expect("subpage");
            (
                subpage.non_uniform.get(&host_page).copied(),
                subpage.table.load(vpn),
            )
        };
        if state == Some(HostPageState::MixedDisjoint) && (pte & PTE_ALIAS_RESIDENT != 0) {
            return Ok(AliasResolution::Resident(SubpageTable::translate_host(
                window_base,
                guest_addr,
                pte,
            )));
        }
        if let Some(resource) = entry.resource.as_ref()
            && entry.flags & libc::MAP_SHARED != 0
            && resource.writable()
        {
            let key = AliasKey {
                resource_id: resource.id(),
                host_off_16k: file_off & !(h_size - 1),
                writable: true,
                shared: true,
            };
            let sub_off = file_off & (h_size - 1);
            let Some(alias_va) =
                self.attach_shared_with_eviction(vpn, key, resource, sub_off, suspended)?
            else {
                return Ok(AliasResolution::NeedsEviction);
            };
            let flags = PTE_MAPPED
                | SubpageTable::logical_flags(entry.protection)
                | PTE_WATCHED
                | PTE_ALIAS_RESIDENT
                | PTE_NON_UNIFORM;
            let updated = SubpageTable::make_pte(window_base, vpn, Some(alias_va), flags);
            self.subpage
                .as_mut()
                .expect("subpage")
                .table
                .store(vpn, updated);
            return Ok(AliasResolution::Resident(alias_va + offset_in_page));
        }
        if !suspended {
            return Ok(AliasResolution::NeedsEviction);
        }
        self.force_host_page_m2(host_page, true)?;
        let pte = self.subpage.as_ref().expect("subpage").table.load(vpn);
        Ok(AliasResolution::Resident(SubpageTable::translate_host(
            window_base,
            guest_addr,
            pte,
        )))
    }

    pub(super) fn attach_shared_with_eviction(
        &mut self,
        vpn: usize,
        key: AliasKey,
        resource: &Arc<FileResource>,
        sub_off: u64,
        suspended: bool,
    ) -> Result<Option<u64>, MappingError> {
        let subpage = self.subpage.as_mut().expect("subpage");
        match subpage
            .pool
            .attach_shared(vpn, key, resource, sub_off, suspended)
        {
            Ok(va) => Ok(Some(va)),
            Err(AliasAllocError::NeedsEviction) if !suspended => Ok(None),
            Err(AliasAllocError::NeedsEviction) => {
                if subpage
                    .pool
                    .evict_cold(&mut subpage.table)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?
                    == 0
                {
                    return Err(io::Error::from_raw_os_error(libc::ENOMEM).into());
                }
                subpage
                    .pool
                    .attach_shared(vpn, key, resource, sub_off, suspended)
                    .map(Some)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))
            }
            Err(error) => Err(Self::map_alias_error_on(&mut self.ledger, error)),
        }
    }

    pub(super) fn attach_private_anon_with_eviction(
        &mut self,
        vpn: usize,
        host_page: u64,
        sub_off: u64,
        zero: bool,
        suspended: bool,
    ) -> Result<u64, MappingError> {
        let subpage = self.subpage.as_mut().expect("subpage");
        match subpage
            .pool
            .attach_private_anon(vpn, host_page, sub_off, zero, suspended)
        {
            Ok(va) => Ok(va),
            Err(AliasAllocError::NeedsEviction) if suspended => {
                if subpage
                    .pool
                    .evict_cold(&mut subpage.table)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?
                    == 0
                {
                    return Err(io::Error::from_raw_os_error(libc::ENOMEM).into());
                }
                subpage
                    .pool
                    .attach_private_anon(vpn, host_page, sub_off, zero, suspended)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))
            }
            Err(AliasAllocError::NeedsEviction) => {
                Err(io::Error::from_raw_os_error(libc::ENOMEM).into())
            }
            Err(error) => Err(Self::map_alias_error_on(&mut self.ledger, error)),
        }
    }

    pub(super) fn attach_private_file_with_eviction(
        &mut self,
        vpn: usize,
        resource: &Arc<FileResource>,
        host_off: u64,
        sub_off: u64,
        suspended: bool,
    ) -> Result<u64, MappingError> {
        let subpage = self.subpage.as_mut().expect("subpage");
        match subpage
            .pool
            .attach_private_file(vpn, resource, host_off, sub_off, suspended)
        {
            Ok(va) => Ok(va),
            Err(AliasAllocError::NeedsEviction) if suspended => {
                if subpage
                    .pool
                    .evict_cold(&mut subpage.table)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?
                    == 0
                {
                    return Err(io::Error::from_raw_os_error(libc::ENOMEM).into());
                }
                subpage
                    .pool
                    .attach_private_file(vpn, resource, host_off, sub_off, suspended)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))
            }
            Err(AliasAllocError::NeedsEviction) => {
                Err(io::Error::from_raw_os_error(libc::ENOMEM).into())
            }
            Err(error) => Err(Self::map_alias_error_on(&mut self.ledger, error)),
        }
    }

    pub(super) fn guest_replace_host_page_with_flags(
        &mut self,
        host_page: u64,
        length: usize,
        native_prot: i32,
        flags: i32,
        info: &SubpageInfo,
    ) -> Result<(), MappingError> {
        let mut owner = ManuallyDrop::new(self.guest.take().expect("live guest"));
        // SAFETY: 遵循地址空间同步契约；失败时通过 `reacquire` 恢复 `PROT_NONE` 保护带。
        let res = unsafe {
            owner.replace(
                host_page as usize,
                length,
                native_prot,
                flags,
                info.resource.as_ref().map(|r| r.file().as_fd()),
                info.file_offset,
            )
        };
        match res {
            Ok(()) => {
                self.guest = Some(ManuallyDrop::into_inner(owner));
                Ok(())
            }
            Err(FixedError::BeforeUpdate(error)) => {
                self.guest = Some(ManuallyDrop::into_inner(owner));
                Err(MappingError::System(error))
            }
            Err(FixedError::NativeUpdate(original)) => {
                match owner.reacquire(host_page as usize, length) {
                    Ok(()) => {
                        self.guest = Some(ManuallyDrop::into_inner(owner));
                        Err(MappingError::System(original))
                    }
                    Err(recovery) => {
                        self.ledger = None;
                        Err(MappingError::Unusable { original, recovery })
                    }
                }
            }
        }
    }

    pub(in super::super) fn guest_protect_host_page(
        &mut self,
        host_page: u64,
        length: usize,
        native_prot: i32,
    ) -> Result<(), MappingError> {
        if let Err(original) = self.guest.as_mut().expect("live guest").protect(
            host_page as usize,
            length,
            native_prot,
        ) {
            self.ledger = None;
            return Err(MappingError::Unusable {
                original,
                recovery: io::Error::other("native host page protection failed"),
            });
        }
        Ok(())
    }

    pub(in super::super) fn guest_reset_host_page(
        &mut self,
        host_page: u64,
    ) -> Result<(), MappingError> {
        self.guest_reset_host_range(host_page, self.host_page_size as usize)
    }

    pub(in super::super) fn guest_reset_host_range(
        &mut self,
        host_page: u64,
        length: usize,
    ) -> Result<(), MappingError> {
        let mut owner = ManuallyDrop::new(self.guest.take().expect("live guest"));
        // SAFETY: 遵循地址空间同步契约；重置主窗口为 `PROT_NONE` 匿名预留。
        let res = unsafe { owner.reset(host_page as usize, length) };
        match res {
            Ok(()) => {
                self.guest = Some(ManuallyDrop::into_inner(owner));
                Ok(())
            }
            Err(FixedError::BeforeUpdate(error)) => {
                self.guest = Some(ManuallyDrop::into_inner(owner));
                Err(MappingError::System(error))
            }
            Err(FixedError::NativeUpdate(original)) => {
                match owner.reacquire(host_page as usize, length) {
                    Ok(()) => {
                        self.guest = Some(ManuallyDrop::into_inner(owner));
                        Err(MappingError::System(original))
                    }
                    Err(recovery) => {
                        self.ledger = None;
                        Err(MappingError::Unusable { original, recovery })
                    }
                }
            }
        }
    }

    pub(in super::super) fn map_alias_error_on(
        ledger: &mut Option<Ledger>,
        error: AliasAllocError,
    ) -> MappingError {
        match error {
            AliasAllocError::NeedsEviction => {
                MappingError::System(io::Error::from_raw_os_error(libc::ENOMEM))
            }
            AliasAllocError::System(error) => MappingError::System(error),
            AliasAllocError::Unusable { original, recovery } => {
                *ledger = None;
                MappingError::Unusable { original, recovery }
            }
        }
    }
}
