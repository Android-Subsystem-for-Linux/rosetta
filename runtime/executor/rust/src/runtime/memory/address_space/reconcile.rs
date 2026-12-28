//! 16 KiB 宿主 4 态宿主页协调状态机（`Empty` / `Uniform` / `M1` / `M2`）。
mod resident;

pub(in crate::runtime) use resident::AliasResolution;

use super::*;
use crate::{
    runtime::memory::{
        FixedError,
        alias_pool::{AliasAllocError, AliasKey},
        subpage::SubpageTable,
    },
    soft_mmu::{PTE_ALIAS_RESIDENT, PTE_MAPPED, PTE_NON_UNIFORM, PTE_WATCHED},
};
use std::{mem::ManuallyDrop, os::fd::AsFd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrevHostState {
    Empty,
    Uniform,
    MixedSameBacking,
    MixedDisjoint,
}

#[derive(Clone)]
struct SubpageInfo {
    vpn: usize,
    protection: i32,
    flags: i32,
    file_offset: u64,
    private_dirty: bool,
    watched: bool,
    resource: Option<Arc<FileResource>>,
}

impl AddressSpace {
    #[inline]
    pub(super) fn host_page_floor(&self, addr: u64) -> u64 {
        addr & !(self.host_page_size - 1)
    }

    #[inline]
    pub(super) fn host_page_ceil(&self, addr: u64) -> u64 {
        let mask = self.host_page_size - 1;
        addr.saturating_add(mask) & !mask
    }

    /// 基于当前尚未修改的 `Ledger` 与 `non_uniform` 推导 `host_page` 的当前硬件态。
    pub(super) fn prev_host_state_from_ledger(&self, host_page: u64) -> PrevHostState {
        let Some(subpage) = self.subpage.as_ref() else {
            return PrevHostState::Empty;
        };
        if let Some(&state) = subpage.non_uniform.get(&host_page) {
            return match state {
                HostPageState::MixedSameBacking => PrevHostState::MixedSameBacking,
                HostPageState::MixedDisjoint => PrevHostState::MixedDisjoint,
            };
        }
        let has_mapped = self.ledger.as_ref().is_some_and(|ledger| {
            !ledger
                .overlapping(host_page..host_page + self.host_page_size)
                .is_empty()
        });
        if has_mapped {
            PrevHostState::Uniform
        } else {
            PrevHostState::Empty
        }
    }

    /// 协调单个 16 KiB 宿主页 `host_page` 到 `Empty` / `Uniform` / `M1` / `M2` 四态之一（调用方显式传入变更前硬件态）。
    pub(super) fn reconcile_host_page(
        &mut self,
        host_page: u64,
        prev: PrevHostState,
        suspended: bool,
        backing_changed: bool,
        replaced_vpns: &[usize],
    ) -> Result<(), MappingError> {
        self.reconcile_host_page_inner(
            host_page,
            prev,
            suspended,
            backing_changed,
            replaced_vpns,
            false,
        )
    }

    /// 供未增删 `Ledger` 映射范围的路径（`protect`、`watch`）协调宿主页。
    pub(super) fn reconcile_host_page_live(
        &mut self,
        host_page: u64,
        suspended: bool,
    ) -> Result<(), MappingError> {
        let prev = self.prev_host_state_from_ledger(host_page);
        self.reconcile_host_page_inner(host_page, prev, suspended, false, &[], false)
    }

    fn force_host_page_m2(&mut self, host_page: u64, suspended: bool) -> Result<(), MappingError> {
        let prev = self.prev_host_state_from_ledger(host_page);
        self.reconcile_host_page_inner(host_page, prev, suspended, false, &[], true)
    }

    fn reconcile_host_page_inner(
        &mut self,
        host_page: u64,
        prev: PrevHostState,
        suspended: bool,
        backing_changed: bool,
        replaced_vpns: &[usize],
        force_m2: bool,
    ) -> Result<(), MappingError> {
        let h_size = self.host_page_size;
        debug_assert!(host_page.is_multiple_of(h_size));
        let subs = self.collect_subpages(host_page);
        let all_empty = subs.iter().all(Option::is_none);
        if all_empty {
            return self.apply_empty_host_page(host_page, prev, suspended);
        }
        // 既有 Uniform/M1 宿主页存在存活的私有脏子页（匿名或曾可写 MAP_PRIVATE）且部分被新 mmap
        // 替换时，不能直接整页替换主窗口以免抹除存活兄弟页的私有 CoW 数据。
        let has_surviving_private_dirty = subs
            .iter()
            .flatten()
            .any(|sub| sub.private_dirty && !replaced_vpns.contains(&sub.vpn));
        let partial_replace_of_primary = backing_changed
            && matches!(
                prev,
                PrevHostState::Uniform | PrevHostState::MixedSameBacking
            )
            && has_surviving_private_dirty;
        let any_private_slot = {
            let subpage = self.subpage.as_ref().expect("subpage mode");
            subs.iter()
                .flatten()
                .any(|sub| subpage.pool.has_private_slot(sub.vpn))
        };
        let same_backing = !force_m2
            && !partial_replace_of_primary
            && !any_private_slot
            && self.subpages_share_backing(&subs);
        if same_backing {
            let first = subs[0].as_ref().expect("all 4 mapped");
            let first_native = Self::native_protection(first.protection);
            // 仅按宿主原生权限（剥离 PROT_EXEC）判定 Uniform，使 [vvar(RO) + vdso(RX)] 命中硬件 Uniform。
            let same_native_prot = subs
                .iter()
                .flatten()
                .all(|sub| !sub.watched && Self::native_protection(sub.protection) == first_native);
            let uniform_flags_ok = (first_native & libc::PROT_WRITE == 0)
                || subs.iter().flatten().all(|sub| sub.flags == first.flags);
            if same_native_prot && uniform_flags_ok {
                return self.apply_uniform_host_page(
                    host_page,
                    prev,
                    backing_changed,
                    suspended,
                    &subs,
                );
            }
            let all_readable = subs
                .iter()
                .flatten()
                .all(|sub| sub.protection & libc::PROT_READ != 0);
            let writable_subs_shareable = subs
                .iter()
                .flatten()
                .filter(|sub| sub.protection & libc::PROT_WRITE != 0 && !sub.watched)
                .all(|sub| {
                    !sub.private_dirty
                        && (sub.flags & libc::MAP_SHARED != 0)
                        && sub.resource.as_ref().is_some_and(|r| r.writable())
                });
            if all_readable && writable_subs_shareable {
                return self.apply_m1_host_page(host_page, prev, backing_changed, suspended, &subs);
            }
        }
        self.apply_m2_host_page(host_page, prev, suspended, &subs, replaced_vpns)
    }

    fn collect_subpages(&self, host_page: u64) -> [Option<SubpageInfo>; 4] {
        let ledger = self.ledger.as_ref().expect("live ledger");
        std::array::from_fn(|idx| {
            let g = host_page + idx as u64 * Self::PAGE_SIZE;
            let (lo, entry) = ledger.get(g)?;
            Some(SubpageInfo {
                vpn: (g >> 12) as usize,
                protection: entry.protection,
                flags: entry.flags,
                file_offset: entry.offset + (g - lo),
                private_dirty: entry.private_dirty,
                watched: self.watched.contains(&g),
                resource: entry.resource.clone(),
            })
        })
    }

    fn subpages_share_backing(&self, subs: &[Option<SubpageInfo>; 4]) -> bool {
        let Some(first) = subs[0].as_ref() else {
            return false;
        };
        if let Some(first_res) = first.resource.as_ref() {
            if !first.file_offset.is_multiple_of(self.host_page_size) {
                return false;
            }
            for (idx, item) in subs.iter().enumerate().skip(1) {
                let Some(sub) = item.as_ref() else {
                    return false;
                };
                let Some(res) = sub.resource.as_ref() else {
                    return false;
                };
                // 同 inode（identity）且文件偏移按 4 KiB 连续即可共享只读主窗口，允许 O_RDONLY + O_RDWR FD 与 PRIVATE/SHARED 混用。
                if res.identity() != first_res.identity()
                    || sub.file_offset != first.file_offset + idx as u64 * Self::PAGE_SIZE
                {
                    return false;
                }
            }
            return true;
        }
        subs.iter().skip(1).all(|item| {
            item.as_ref()
                .is_some_and(|sub| sub.resource.is_none() && sub.flags == first.flags)
        })
    }

    /// 构造主窗口 `PROT_READ` / 只读 `Uniform` 替换使用的标志：只要任一子页为 `MAP_PRIVATE`，
    /// 即以 `MAP_PRIVATE` 映射主窗口，避免 `F_SEAL_WRITE` 文件报 `EPERM`。
    fn primary_window_flags(subs: &[Option<SubpageInfo>; 4]) -> i32 {
        let first = subs[0].as_ref().expect("all 4 mapped");
        if subs
            .iter()
            .flatten()
            .any(|sub| sub.flags & libc::MAP_PRIVATE != 0)
        {
            (first.flags & !libc::MAP_SHARED) | libc::MAP_PRIVATE
        } else {
            first.flags
        }
    }

    fn apply_empty_host_page(
        &mut self,
        host_page: u64,
        prev: PrevHostState,
        suspended: bool,
    ) -> Result<(), MappingError> {
        let base_vpn = (host_page >> 12) as usize;
        if let Some(subpage) = self.subpage.as_mut() {
            subpage
                .pool
                .detach_vpns(base_vpn..base_vpn + 4, suspended)
                .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
            if matches!(
                prev,
                PrevHostState::MixedSameBacking | PrevHostState::MixedDisjoint
            ) {
                for vpn in base_vpn..base_vpn + 4 {
                    subpage.table.store(vpn, 0);
                }
            }
            subpage.non_uniform.remove(&host_page);
        }
        if matches!(
            prev,
            PrevHostState::Uniform | PrevHostState::MixedSameBacking
        ) {
            self.guest_reset_host_page(host_page)?;
        }
        Ok(())
    }

    fn apply_uniform_host_page(
        &mut self,
        host_page: u64,
        prev: PrevHostState,
        backing_changed: bool,
        suspended: bool,
        subs: &[Option<SubpageInfo>; 4],
    ) -> Result<(), MappingError> {
        let first = subs[0].as_ref().expect("all 4 mapped");
        let base_vpn = (host_page >> 12) as usize;
        let h_size = self.host_page_size as usize;
        let native_prot = Self::native_protection(first.protection);
        let reuse_primary = !backing_changed
            && matches!(
                prev,
                PrevHostState::Uniform | PrevHostState::MixedSameBacking
            );
        if reuse_primary {
            self.guest_protect_host_page(host_page, h_size, native_prot)?;
        } else {
            let flags = if native_prot & libc::PROT_WRITE == 0 {
                Self::primary_window_flags(subs)
            } else {
                first.flags
            };
            self.guest_replace_host_page_with_flags(host_page, h_size, native_prot, flags, first)?;
        }
        let subpage = self.subpage.as_mut().expect("subpage mode");
        subpage
            .pool
            .detach_vpns(base_vpn..base_vpn + 4, suspended)
            .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
        subpage.non_uniform.remove(&host_page);
        // Uniform 宿主页遵循 `PTE == 0` 零脏页契约：仅当旧态为 M1/M2 时才回清为 0。
        if matches!(
            prev,
            PrevHostState::MixedSameBacking | PrevHostState::MixedDisjoint
        ) {
            for idx in 0..4 {
                subpage.table.store(base_vpn + idx, 0);
            }
        }
        Ok(())
    }

    fn apply_m1_host_page(
        &mut self,
        host_page: u64,
        prev: PrevHostState,
        backing_changed: bool,
        suspended: bool,
        subs: &[Option<SubpageInfo>; 4],
    ) -> Result<(), MappingError> {
        let first = subs[0].as_ref().expect("all 4 mapped");
        let h_size = self.host_page_size as usize;
        let reuse_primary = !backing_changed
            && matches!(
                prev,
                PrevHostState::Uniform | PrevHostState::MixedSameBacking
            );
        if reuse_primary {
            self.guest_protect_host_page(host_page, h_size, libc::PROT_READ)?;
        } else {
            let flags = Self::primary_window_flags(subs);
            self.guest_replace_host_page_with_flags(
                host_page,
                h_size,
                libc::PROT_READ,
                flags,
                first,
            )?;
        }
        let window_base = self.guest.as_ref().expect("live guest").base();
        for (idx, item) in subs.iter().enumerate() {
            let sub = item.as_ref().expect("all 4 mapped");
            let writable_unwatched = sub.protection & libc::PROT_WRITE != 0 && !sub.watched;
            if writable_unwatched {
                let resource = sub
                    .resource
                    .as_ref()
                    .expect("M1 writable subpage is MAP_SHARED file-backed");
                let key = AliasKey {
                    resource_id: resource.id(),
                    host_off_16k: first.file_offset,
                    writable: true,
                    shared: true,
                };
                let sub_off = idx as u64 * Self::PAGE_SIZE;
                let alias_va =
                    self.attach_shared_with_eviction(sub.vpn, key, resource, sub_off, suspended)?;
                let mut flags =
                    PTE_MAPPED | SubpageTable::logical_flags(sub.protection) | PTE_NON_UNIFORM;
                if alias_va.is_some() {
                    flags |= PTE_ALIAS_RESIDENT;
                }
                let pte = SubpageTable::make_pte(window_base, sub.vpn, alias_va, flags);
                self.subpage
                    .as_mut()
                    .expect("subpage")
                    .table
                    .store(sub.vpn, pte);
            } else {
                // M1 只读/可执行/受监视子页直走主窗口（`PROT_READ`），保持 `PTE == 0` 零额外查找。
                let subpage = self.subpage.as_mut().expect("subpage");
                subpage
                    .pool
                    .detach_vpns([sub.vpn], suspended)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
                if subpage.table.load(sub.vpn) != 0 {
                    subpage.table.store(sub.vpn, 0);
                }
            }
        }
        self.subpage
            .as_mut()
            .expect("subpage")
            .non_uniform
            .insert(host_page, HostPageState::MixedSameBacking);
        Ok(())
    }

    fn apply_m2_host_page(
        &mut self,
        host_page: u64,
        prev: PrevHostState,
        suspended: bool,
        subs: &[Option<SubpageInfo>; 4],
        replaced_vpns: &[usize],
    ) -> Result<(), MappingError> {
        let h_size = self.host_page_size;
        let window_base = self.guest.as_ref().expect("live guest").base();
        // Uniform/M1 -> M2 降级前先抢救存活的私有 CoW/匿名子页，再重置主窗口为 PROT_NONE。
        if matches!(
            prev,
            PrevHostState::Uniform | PrevHostState::MixedSameBacking
        ) {
            self.preserve_private_subpages(host_page, subs, replaced_vpns, suspended)?;
            self.guest_reset_host_page(host_page)?;
        }
        for (idx, item) in subs.iter().enumerate() {
            let vpn = ((host_page >> 12) as usize) + idx;
            let Some(sub) = item.as_ref() else {
                let subpage = self.subpage.as_mut().expect("subpage");
                subpage
                    .pool
                    .detach_vpns([vpn], suspended)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
                subpage.table.store(vpn, 0);
                continue;
            };
            let logical = SubpageTable::logical_flags(sub.protection);
            let watched_bit = if sub.watched { PTE_WATCHED } else { 0 };
            if sub.protection & (libc::PROT_READ | libc::PROT_WRITE) == 0 {
                let subpage = self.subpage.as_mut().expect("subpage");
                subpage
                    .pool
                    .detach_vpns([vpn], suspended)
                    .map_err(|e| Self::map_alias_error_on(&mut self.ledger, e))?;
                let pte = SubpageTable::make_pte(
                    window_base,
                    vpn,
                    None,
                    PTE_MAPPED | logical | watched_bit | PTE_NON_UNIFORM,
                );
                subpage.table.store(vpn, pte);
                continue;
            }
            let alias_va = if sub.private_dirty {
                if let Some(resource) = sub.resource.as_ref() {
                    let host_off = sub.file_offset & !(h_size - 1);
                    let sub_off = sub.file_offset & (h_size - 1);
                    Some(self.attach_private_file_with_eviction(
                        vpn, resource, host_off, sub_off, suspended,
                    )?)
                } else {
                    let sub_off = idx as u64 * Self::PAGE_SIZE;
                    Some(self.attach_private_anon_with_eviction(
                        vpn,
                        host_page,
                        sub_off,
                        replaced_vpns.contains(&vpn),
                        suspended,
                    )?)
                }
            } else {
                let resource = sub
                    .resource
                    .as_ref()
                    .expect("shareable mapping has backing");
                let shared = sub.flags & libc::MAP_SHARED != 0;
                let writable =
                    shared && (sub.protection & libc::PROT_WRITE != 0) && resource.writable();
                let key = AliasKey {
                    resource_id: resource.id(),
                    host_off_16k: sub.file_offset & !(h_size - 1),
                    writable,
                    shared,
                };
                let sub_off = sub.file_offset & (h_size - 1);
                self.attach_shared_with_eviction(vpn, key, resource, sub_off, suspended)?
            };
            let mut flags = PTE_MAPPED | logical | watched_bit | PTE_NON_UNIFORM;
            if alias_va.is_some() {
                flags |= PTE_ALIAS_RESIDENT;
            }
            let pte = SubpageTable::make_pte(window_base, vpn, alias_va, flags);
            self.subpage
                .as_mut()
                .expect("subpage")
                .table
                .store(vpn, pte);
        }
        self.subpage
            .as_mut()
            .expect("subpage")
            .non_uniform
            .insert(host_page, HostPageState::MixedDisjoint);
        Ok(())
    }

    fn preserve_private_subpages(
        &mut self,
        host_page: u64,
        subs: &[Option<SubpageInfo>; 4],
        replaced_vpns: &[usize],
        suspended: bool,
    ) -> Result<(), MappingError> {
        let h_size = self.host_page_size;
        let window_base = self.guest.as_ref().expect("live guest").base();
        for (idx, item) in subs.iter().enumerate() {
            let Some(sub) = item.as_ref() else { continue };
            if !sub.private_dirty || replaced_vpns.contains(&sub.vpn) {
                continue;
            }
            if self
                .subpage
                .as_ref()
                .expect("subpage")
                .pool
                .has_private_slot(sub.vpn)
            {
                continue;
            }
            let mut buf = [0u8; Self::PAGE_SIZE as usize];
            let src = window_base + host_page + idx as u64 * Self::PAGE_SIZE;
            let copied = self.copy_host_bytes_best_effort(src, &mut buf);
            let dst = if let Some(resource) = sub.resource.as_ref() {
                let host_off = sub.file_offset & !(h_size - 1);
                let sub_off = sub.file_offset & (h_size - 1);
                self.attach_private_file_with_eviction(
                    sub.vpn, resource, host_off, sub_off, suspended,
                )?
            } else {
                let sub_off = idx as u64 * Self::PAGE_SIZE;
                self.attach_private_anon_with_eviction(
                    sub.vpn, host_page, sub_off, false, suspended,
                )?
            };
            if copied != 0 {
                // SAFETY: `dst` 指向刚建立的 RW 私有槽内 4 KiB 区间，无并发读者。
                unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), dst as *mut u8, copied) };
            }
        }
        Ok(())
    }

    fn copy_host_bytes_best_effort(&self, host_addr: u64, dst: &mut [u8]) -> usize {
        if crate::runtime::signal::Registration::has_source_fixup()
            // SAFETY: 同步信号 fixup 可用且 `host_addr` 位于存活主窗口内。
            && unsafe { crate::runtime::asm::source_copy(dst, host_addr) }.is_ok()
        {
            return dst.len();
        }
        let local = libc::iovec {
            iov_base: dst.as_mut_ptr().cast(),
            iov_len: dst.len(),
        };
        let remote = libc::iovec {
            iov_base: host_addr as *mut libc::c_void,
            iov_len: dst.len(),
        };
        // SAFETY: 读取当前进程存活主窗口；截断文件或越界返回短读/错误，不崩溃。
        let n = unsafe { libc::process_vm_readv(self.pid, &local, 1, &remote, 1, 0) };
        if n > 0 { n as usize } else { 0 }
    }
}
