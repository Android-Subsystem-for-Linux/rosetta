//! 16 KiB 宿主 Mixed（M2 / M1 可写）子页的固定别名池（128 MiB Reservation）：
//! 支持连续扩展区合并（Extent Coalescing）以压缩内核 VMA 数量、`AliasKey` 共享去重、
//! `MAP_PRIVATE`/匿名页固定私有槽、无锁热路径延迟隔离（quarantine）与冷 25% LRU 淘汰。
mod extents;

use super::{FixedError, Reservation, subpage::SubpageTable};
use crate::{
    runtime::files::FileResource,
    soft_mmu::{PTE_ALIAS_RESIDENT, PTE_DELTA_MASK, PTE_EFF_R, PTE_EFF_W},
};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    os::fd::AsFd,
    sync::Arc,
};

pub(in crate::runtime) const DEFAULT_POOL_BYTES: usize = 128 * 1024 * 1024;
const SELINUX_FALLBACK_MAX_MAP_COUNT: usize = 8192;

/// 可共享的 16 KiB 后备别名键：不同打开描述（`resource_id`）或不同权限/共享标志绝不混用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(in crate::runtime) struct AliasKey {
    pub resource_id: u64,
    pub host_off_16k: u64,
    pub writable: bool,
    pub shared: bool,
}

#[derive(Debug)]
pub(in crate::runtime) enum AliasAllocError {
    /// 槽位或 VMA 预算耗尽；调用方须释放 `ExecutionPermit` 并在 `RunControl::suspend()` 下淘汰冷槽后重试。
    NeedsEviction,
    System(io::Error),
    Unusable {
        original: io::Error,
        recovery: io::Error,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotKind {
    Shared(AliasKey),
    /// 归属某个 guest 16 KiB 宿主页 `H` 的固定匿名私有槽（最多承载 `H` 内 4 个匿名 4 KiB 子页）。
    PrivateAnon(u64),
    /// 归属可写 `MAP_PRIVATE` 文件映射的固定私有 CoW 槽（不可淘汰，防止丢失 CoW 脏页）。
    PrivateFile,
}

struct SlotMeta {
    kind: SlotKind,
    resident_vpns: Vec<usize>,
    last_used: u64,
    /// 持有后备文件强引用，确保映射槽存续期间 FD 不被回收。
    _backing: Option<Arc<FileResource>>,
}

pub(in crate::runtime) struct AliasPool {
    reservation: Reservation,
    slot_bytes: usize,
    total_slots: u32,
    vma_budget: usize,
    /// 当前池内已建立的非 `PROT_NONE` VMA 区间（`start_slot -> count`），用于精确计量 VMA 压力。
    mapped_extents: BTreeMap<u32, u32>,
    /// 合并后的空闲槽区间（`start_slot -> count`），支持连续 extent 分配。
    free_runs: BTreeMap<u32, u32>,
    slots: Vec<Option<SlotMeta>>,
    by_key: HashMap<AliasKey, u32>,
    private_anon_by_host_page: HashMap<u64, u32>,
    subpage_slot: HashMap<usize, u32>,
    quarantine: Vec<u32>,
    epoch: u64,
}

impl AliasPool {
    pub(in crate::runtime) fn new(slot_bytes: usize) -> io::Result<Self> {
        let max_map_count = read_max_map_count();
        let vma_budget = (max_map_count / 4).clamp(512, 4096);
        Self::new_with_config(DEFAULT_POOL_BYTES, slot_bytes, vma_budget)
    }

    pub(in crate::runtime) fn new_with_config(
        pool_bytes: usize,
        slot_bytes: usize,
        vma_budget: usize,
    ) -> io::Result<Self> {
        if slot_bytes == 0
            || !slot_bytes.is_power_of_two()
            || !pool_bytes.is_multiple_of(slot_bytes)
        {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let total_slots = u32::try_from(pool_bytes / slot_bytes)
            .map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let reservation = Reservation::new(pool_bytes)?;
        let mut free_runs = BTreeMap::new();
        free_runs.insert(0, total_slots);
        let mut slots = Vec::with_capacity(total_slots as usize);
        slots.resize_with(total_slots as usize, || None);
        Ok(Self {
            reservation,
            slot_bytes,
            total_slots,
            vma_budget: vma_budget.max(2),
            mapped_extents: BTreeMap::new(),
            free_runs,
            slots,
            by_key: HashMap::new(),
            private_anon_by_host_page: HashMap::new(),
            subpage_slot: HashMap::new(),
            quarantine: Vec::new(),
            epoch: 1,
        })
    }

    #[inline]
    pub(in crate::runtime) fn base(&self) -> u64 {
        self.reservation.base()
    }

    #[inline]
    pub(in crate::runtime) fn capacity(&self) -> usize {
        self.reservation.capacity()
    }

    #[inline]
    pub(in crate::runtime) fn slot_base(&self, slot: u32) -> u64 {
        self.reservation.base() + u64::from(slot) * self.slot_bytes as u64
    }

    #[inline]
    pub(in crate::runtime) fn has_private_slot(&self, vpn: usize) -> bool {
        self.subpage_slot.get(&vpn).is_some_and(|&idx| {
            self.slots[idx as usize]
                .as_ref()
                .is_some_and(|meta| !matches!(meta.kind, SlotKind::Shared(_)))
        })
    }

    #[inline]
    pub(in crate::runtime) fn is_near_capacity(&self, extra_slots: usize) -> bool {
        let free: usize = self.free_runs.values().map(|&n| n as usize).sum();
        free < extra_slots || self.mapped_extents.len() + extra_slots > self.vma_budget
    }

    #[cfg(test)]
    pub(in crate::runtime) fn vma_count(&self) -> usize {
        self.mapped_extents.len()
    }

    #[cfg(test)]
    pub(in crate::runtime) fn live_slot_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    fn next_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.epoch
    }

    /// 将 `vpn` 绑定到共享（或只读文件）别名槽，返回 4 KiB 对齐的宿主基址（已含 `sub_off`）。
    pub(in crate::runtime) fn attach_shared(
        &mut self,
        vpn: usize,
        key: AliasKey,
        resource: &Arc<FileResource>,
        sub_off: u64,
        suspended: bool,
    ) -> Result<u64, AliasAllocError> {
        let epoch = self.next_epoch();
        if let Some(&slot_idx) = self.by_key.get(&key) {
            self.bind_vpn_to_slot(vpn, slot_idx, epoch, suspended)?;
            return Ok(self.slot_base(slot_idx) + sub_off);
        }
        if self.mapped_extents.len() >= self.vma_budget {
            return Err(AliasAllocError::NeedsEviction);
        }
        let Some(slot_idx) = self.alloc_run(1) else {
            return Err(AliasAllocError::NeedsEviction);
        };
        let prot = if key.writable {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        let flags = libc::MAP_FIXED
            | if key.shared {
                libc::MAP_SHARED
            } else {
                libc::MAP_PRIVATE
            };
        // SAFETY: 新分配的空闲槽处于 `PROT_NONE`，无任何并发读者引用。
        let res = unsafe {
            self.reservation.replace(
                slot_idx as usize * self.slot_bytes,
                self.slot_bytes,
                prot,
                flags,
                Some(resource.file().as_fd()),
                key.host_off_16k,
            )
        };
        self.finish_map_replace(slot_idx, 1, res)?;
        self.record_extent(slot_idx, 1);
        self.slots[slot_idx as usize] = Some(SlotMeta {
            kind: SlotKind::Shared(key),
            resident_vpns: Vec::new(),
            last_used: epoch,
            _backing: Some(Arc::clone(resource)),
        });
        self.by_key.insert(key, slot_idx);
        self.bind_vpn_to_slot(vpn, slot_idx, epoch, suspended)?;
        Ok(self.slot_base(slot_idx) + sub_off)
    }

    /// 将匿名子页 `vpn` 绑定到宿主页 `host_page` 的固定匿名私有 RW 槽（按 `sub_off` 定位，必要时清零）。
    pub(in crate::runtime) fn attach_private_anon(
        &mut self,
        vpn: usize,
        host_page: u64,
        sub_off: u64,
        zero_subpage: bool,
        suspended: bool,
    ) -> Result<u64, AliasAllocError> {
        let epoch = self.next_epoch();
        if let Some(&slot_idx) = self.private_anon_by_host_page.get(&host_page) {
            let va = self.slot_base(slot_idx) + sub_off;
            if zero_subpage {
                // SAFETY: 匿名槽已以 RW 映射且调用方持有独占修改权（或该 4 KiB 子页刚新建/重映射）。
                unsafe { std::ptr::write_bytes(va as *mut u8, 0, 4096) };
            }
            self.bind_vpn_to_slot(vpn, slot_idx, epoch, suspended)?;
            return Ok(va);
        }
        if self.mapped_extents.len() >= self.vma_budget {
            return Err(AliasAllocError::NeedsEviction);
        }
        let Some(slot_idx) = self.alloc_run(1) else {
            return Err(AliasAllocError::NeedsEviction);
        };
        // SAFETY: 空闲槽处于 `PROT_NONE`，映射为新的匿名私有 RW 页，初始全零。
        let res = unsafe {
            self.reservation.replace(
                slot_idx as usize * self.slot_bytes,
                self.slot_bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                None,
                0,
            )
        };
        self.finish_map_replace(slot_idx, 1, res)?;
        self.record_extent(slot_idx, 1);
        self.slots[slot_idx as usize] = Some(SlotMeta {
            kind: SlotKind::PrivateAnon(host_page),
            resident_vpns: Vec::new(),
            last_used: epoch,
            _backing: None,
        });
        self.private_anon_by_host_page.insert(host_page, slot_idx);
        self.bind_vpn_to_slot(vpn, slot_idx, epoch, suspended)?;
        Ok(self.slot_base(slot_idx) + sub_off)
    }

    /// 为可写 `MAP_PRIVATE` 文件映射子页分配固定私有 CoW 槽（不可淘汰，保持独立私有脏页）。
    pub(in crate::runtime) fn attach_private_file(
        &mut self,
        vpn: usize,
        resource: &Arc<FileResource>,
        host_off_16k: u64,
        sub_off: u64,
        suspended: bool,
    ) -> Result<u64, AliasAllocError> {
        let epoch = self.next_epoch();
        if let Some(&slot_idx) = self.subpage_slot.get(&vpn)
            && self.slots[slot_idx as usize]
                .as_ref()
                .is_some_and(|meta| meta.kind == SlotKind::PrivateFile)
        {
            self.bind_vpn_to_slot(vpn, slot_idx, epoch, suspended)?;
            return Ok(self.slot_base(slot_idx) + sub_off);
        }
        if self.mapped_extents.len() >= self.vma_budget {
            return Err(AliasAllocError::NeedsEviction);
        }
        let Some(slot_idx) = self.alloc_run(1) else {
            return Err(AliasAllocError::NeedsEviction);
        };
        // SAFETY: 空闲槽处于 `PROT_NONE`，以 `MAP_PRIVATE` 映射后备文件，写时复制私有化。
        let res = unsafe {
            self.reservation.replace(
                slot_idx as usize * self.slot_bytes,
                self.slot_bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_PRIVATE,
                Some(resource.file().as_fd()),
                host_off_16k,
            )
        };
        self.finish_map_replace(slot_idx, 1, res)?;
        self.record_extent(slot_idx, 1);
        self.slots[slot_idx as usize] = Some(SlotMeta {
            kind: SlotKind::PrivateFile,
            resident_vpns: Vec::new(),
            last_used: epoch,
            _backing: Some(Arc::clone(resource)),
        });
        self.bind_vpn_to_slot(vpn, slot_idx, epoch, suspended)?;
        Ok(self.slot_base(slot_idx) + sub_off)
    }

    /// 解除一批 `vpn` 对别名槽的引用；`active_subpages` 归零的槽在 `suspended == true` 时合并
    /// `reset` 立即归还，否则进入 `quarantine` 待下次 `RunControl::suspend()` 释放。
    pub(in crate::runtime) fn detach_vpns(
        &mut self,
        vpns: impl IntoIterator<Item = usize>,
        suspended: bool,
    ) -> Result<(), AliasAllocError> {
        let mut freed = Vec::new();
        for vpn in vpns {
            let Some(slot_idx) = self.subpage_slot.remove(&vpn) else {
                continue;
            };
            let should_free = if let Some(meta) = self.slots[slot_idx as usize].as_mut() {
                if let Some(pos) = meta.resident_vpns.iter().position(|&v| v == vpn) {
                    meta.resident_vpns.swap_remove(pos);
                }
                meta.resident_vpns.is_empty()
            } else {
                false
            };
            if should_free {
                self.drop_slot_meta(slot_idx);
                freed.push(slot_idx);
            }
        }
        if freed.is_empty() {
            return Ok(());
        }
        if suspended {
            self.reset_slots(freed)
        } else {
            self.quarantine.extend(freed);
            Ok(())
        }
    }

    /// 清理没有 `vpn` 引用的残留共享槽（例如 `ensure_shared_extent` 后部分页被中途跳过）。
    pub(in crate::runtime) fn prune_unused_shared(
        &mut self,
        suspended: bool,
    ) -> Result<(), AliasAllocError> {
        let mut unused = Vec::new();
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(meta) = slot
                && matches!(meta.kind, SlotKind::Shared(_))
                && meta.resident_vpns.is_empty()
            {
                unused.push(idx as u32);
            }
        }
        if unused.is_empty() {
            return Ok(());
        }
        for &idx in &unused {
            self.drop_slot_meta(idx);
        }
        if suspended {
            self.reset_slots(unused)
        } else {
            self.quarantine.extend(unused);
            Ok(())
        }
    }

    /// 在 `RunControl::suspend()` 下排空所有隔离槽（无并发读者引用）。
    pub(in crate::runtime) fn drain_quarantine(&mut self) -> Result<(), AliasAllocError> {
        if self.quarantine.is_empty() {
            return Ok(());
        }
        let slots = std::mem::take(&mut self.quarantine);
        self.reset_slots(slots)
    }

    /// 在 `RunControl::suspend()` 下淘汰最冷的 25% 可淘汰共享槽，清除其对应 PTE 驻留位并批量 `reset`。
    pub(in crate::runtime) fn evict_cold(
        &mut self,
        table: &mut SubpageTable,
    ) -> Result<usize, AliasAllocError> {
        self.drain_quarantine()?;
        let mut candidates: Vec<(u64, u32)> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let meta = slot.as_ref()?;
                matches!(meta.kind, SlotKind::Shared(_)).then_some((meta.last_used, idx as u32))
            })
            .collect();
        if candidates.is_empty() {
            return Ok(0);
        }
        candidates.sort_unstable_by_key(|&(epoch, _)| epoch);
        let target = (candidates.len() / 4).max(1);
        let mut victims = Vec::with_capacity(target);
        for &(_, slot_idx) in &candidates[..target] {
            if let Some(meta) = self.drop_slot_meta(slot_idx) {
                for vpn in meta.resident_vpns {
                    self.subpage_slot.remove(&vpn);
                    let cur = table.load(vpn);
                    let cleared =
                        cur & !(PTE_DELTA_MASK | PTE_ALIAS_RESIDENT | PTE_EFF_R | PTE_EFF_W);
                    table.store(vpn, cleared);
                }
                victims.push(slot_idx);
            }
        }
        let evicted = victims.len();
        self.reset_slots(victims)?;
        Ok(evicted)
    }

    /// 整窗归还时 O(active_extents) 清空整个别名池。
    pub(in crate::runtime) fn clear_all(&mut self) -> Result<(), AliasAllocError> {
        self.by_key.clear();
        self.private_anon_by_host_page.clear();
        self.subpage_slot.clear();
        self.quarantine.clear();
        for slot in &mut self.slots {
            *slot = None;
        }
        let extents: Vec<(u32, u32)> = std::mem::take(&mut self.mapped_extents)
            .into_iter()
            .collect();
        for (start, len) in extents {
            // SAFETY: 整窗归还已排空全部执行线程，无并发读者。
            let res = unsafe {
                self.reservation.reset(
                    start as usize * self.slot_bytes,
                    len as usize * self.slot_bytes,
                )
            };
            self.finish_reset_replace(start, len, res)?;
        }
        self.free_runs.clear();
        self.free_runs.insert(0, self.total_slots);
        Ok(())
    }

    fn bind_vpn_to_slot(
        &mut self,
        vpn: usize,
        slot_idx: u32,
        epoch: u64,
        suspended: bool,
    ) -> Result<(), AliasAllocError> {
        let old_slot = self.subpage_slot.insert(vpn, slot_idx);
        if let Some(meta) = self.slots[slot_idx as usize].as_mut() {
            if !meta.resident_vpns.contains(&vpn) {
                meta.resident_vpns.push(vpn);
            }
            meta.last_used = epoch;
        }
        if let Some(old_slot) = old_slot
            && old_slot != slot_idx
        {
            self.release_vpn_from_slot(old_slot, vpn, suspended)?;
        }
        Ok(())
    }

    fn release_vpn_from_slot(
        &mut self,
        slot_idx: u32,
        vpn: usize,
        suspended: bool,
    ) -> Result<(), AliasAllocError> {
        let should_free = if let Some(meta) = self.slots[slot_idx as usize].as_mut() {
            if let Some(pos) = meta.resident_vpns.iter().position(|&v| v == vpn) {
                meta.resident_vpns.swap_remove(pos);
            }
            meta.resident_vpns.is_empty()
        } else {
            false
        };
        if !should_free {
            return Ok(());
        }
        self.drop_slot_meta(slot_idx);
        if suspended {
            self.reset_slots(vec![slot_idx])
        } else {
            self.quarantine.push(slot_idx);
            Ok(())
        }
    }

    fn drop_slot_meta(&mut self, slot_idx: u32) -> Option<SlotMeta> {
        let meta = self.slots[slot_idx as usize].take()?;
        match meta.kind {
            SlotKind::Shared(key) => {
                self.by_key.remove(&key);
            }
            SlotKind::PrivateAnon(host_page) => {
                self.private_anon_by_host_page.remove(&host_page);
            }
            SlotKind::PrivateFile => {}
        }
        Some(meta)
    }
}

fn read_max_map_count() -> usize {
    std::fs::read_to_string("/proc/sys/vm/max_map_count")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&v| v >= 2048)
        .unwrap_or(SELINUX_FALLBACK_MAX_MAP_COUNT)
}
