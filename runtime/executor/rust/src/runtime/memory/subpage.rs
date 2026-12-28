//! 16 KiB 宿主子页 4 KiB 虚拟化的平坦 4 KiB PTE 数组（312 GiB 窗口对应 624 MiB 懒提交匿名区）。
//! 4 KiB 宿主从不构造本结构（零虚拟地址与零物理页开销）。
use crate::{
    runtime::mmap::Mapping as MmapRegion,
    soft_mmu::{
        PTE_ALIAS_RESIDENT, PTE_DELTA_MASK, PTE_DIRECT_WINDOW, PTE_EFF_R, PTE_EFF_W, PTE_LOGICAL_R,
        PTE_LOGICAL_W, PTE_LOGICAL_X, PTE_MAPPED, PTE_TRANSITION, PTE_WATCHED,
    },
};
use rustix::mm::ProtFlags;
use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
};

pub(in crate::runtime) struct SubpageTable {
    mapping: MmapRegion,
    page_count: usize,
    /// 记录是否写入过非零 PTE，供整窗归还时决定是否调用 `MADV_DONTNEED`。
    has_writes: bool,
}

impl SubpageTable {
    /// 按 guest 窗口字节容量 `capacity` 分配平坦 4 KiB PTE 表（每 4 KiB 1 个 `AtomicU64`）。
    pub(in crate::runtime) fn new(capacity: u64, real_host_page_size: usize) -> io::Result<Self> {
        let page_count = usize::try_from(capacity >> 12)
            .map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let raw_bytes = page_count
            .checked_mul(size_of::<AtomicU64>())
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let bytes = raw_bytes
            .checked_add(real_host_page_size - 1)
            .map(|n| n & !(real_host_page_size - 1))
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let mapping = MmapRegion::anonymous(bytes, ProtFlags::READ | ProtFlags::WRITE)?;
        Ok(Self {
            mapping,
            page_count,
            has_writes: false,
        })
    }

    #[inline]
    pub(in crate::runtime) fn base(&self) -> u64 {
        self.mapping.as_ptr() as u64
    }

    #[inline]
    fn slot(&self, vpn: usize) -> &AtomicU64 {
        assert!(vpn < self.page_count, "subpage VPN {vpn} out of bounds");
        // SAFETY: `self.mapping` 覆盖 `page_count * 8` 字节且按宿主页对齐。
        unsafe { &*self.mapping.as_ptr().cast::<AtomicU64>().add(vpn) }
    }

    #[inline]
    pub(in crate::runtime) fn load(&self, vpn: usize) -> u64 {
        self.slot(vpn).load(Ordering::Acquire)
    }

    #[inline]
    pub(in crate::runtime) fn store(&mut self, vpn: usize, value: u64) {
        if value != 0 {
            self.has_writes = true;
        }
        self.slot(vpn).store(value, Ordering::Release);
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn load_guest(&self, guest_addr: u64) -> Option<u64> {
        let vpn = usize::try_from(guest_addr >> 12).ok()?;
        (vpn < self.page_count).then(|| self.load(vpn))
    }

    /// 整窗归还时用 `MADV_DONTNEED` O(1) 清零并归还物理页；未写入过时零 syscall 跳过。
    pub(in crate::runtime) fn clear_all(&mut self) -> io::Result<()> {
        if !self.has_writes {
            return Ok(());
        }
        // SAFETY: 调用方已排空执行线程并持有 `AddressSpace` 独占权。
        unsafe { self.mapping.dontneed(0, self.mapping.len())? };
        self.has_writes = false;
        Ok(())
    }

    /// 统一的 PTE 构造函数：由逻辑权限、监视、驻留与过渡状态自动推导 `EFF_R` 与 `EFF_W`，
    /// 杜绝不一致位组合。
    #[inline]
    pub(in crate::runtime) fn make_pte(
        window_base: u64,
        vpn: usize,
        host_4k_va: Option<u64>,
        flags: u64,
    ) -> u64 {
        let flags = flags & !(PTE_DELTA_MASK | PTE_EFF_R | PTE_EFF_W);
        debug_assert_eq!(
            flags & PTE_DIRECT_WINDOW,
            0,
            "Uniform and M1 direct-window subpages must keep PTE == 0"
        );
        let mapped = flags & PTE_MAPPED != 0;
        let resident = flags & PTE_ALIAS_RESIDENT != 0;
        let transition = flags & PTE_TRANSITION != 0;
        let watched = flags & PTE_WATCHED != 0;
        let delta = match host_4k_va {
            Some(va) if resident => {
                debug_assert!(va.is_multiple_of(4096));
                debug_assert!(window_base.is_multiple_of(4096));
                let guest_4k = (vpn as u64) << 12;
                va.wrapping_sub(window_base.wrapping_add(guest_4k)) & PTE_DELTA_MASK
            }
            _ => 0,
        };
        let eff_r = if mapped && resident && !transition && (flags & PTE_LOGICAL_R != 0) {
            PTE_EFF_R
        } else {
            0
        };
        let eff_w = if mapped && resident && !transition && !watched && (flags & PTE_LOGICAL_W != 0)
        {
            PTE_EFF_W
        } else {
            0
        };
        delta | flags | eff_r | eff_w
    }

    #[inline]
    pub(in crate::runtime) const fn logical_flags(protection: i32) -> u64 {
        let mut flags = 0u64;
        if protection & libc::PROT_READ != 0 {
            flags |= PTE_LOGICAL_R;
        }
        if protection & libc::PROT_WRITE != 0 {
            flags |= PTE_LOGICAL_W;
        }
        if protection & libc::PROT_EXEC != 0 {
            flags |= PTE_LOGICAL_X;
        }
        flags
    }

    #[inline]
    pub(in crate::runtime) const fn translate_host(
        window_base: u64,
        guest_addr: u64,
        pte: u64,
    ) -> u64 {
        (pte & PTE_DELTA_MASK)
            .wrapping_add(window_base)
            .wrapping_add(guest_addr)
    }

    /// 从 `Frame.page_table` 直接无锁读取单条 4 KiB PTE（供 `Gate` 与跨页跳板使用）。
    ///
    /// # Safety
    /// 若 `page_table != 0`，必须指向存活 `SubpageTable` 基址且其覆盖 `window_size >> 12` 项。
    #[inline]
    pub(in crate::runtime) unsafe fn read_raw(
        page_table: u64,
        window_size: u64,
        guest_addr: u64,
    ) -> Option<u64> {
        if page_table == 0 || guest_addr >= window_size {
            return None;
        }
        let vpn = (guest_addr >> 12) as usize;
        // SAFETY: `guest_addr < window_size` 且调用方保证 `page_table` 存活覆盖该窗口。
        Some(unsafe { &*(page_table as *const AtomicU64).add(vpn) }.load(Ordering::Acquire))
    }
}
