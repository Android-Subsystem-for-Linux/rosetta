//! 稀疏 guest VA 窗口：以 `PROT_NONE | MAP_NORESERVE` 保留 4 GiB 保护带 + 32 GiB 窗口，
//! 按用例动态激活 FEX 稀疏页并在测试间 `MADV_DONTNEED` + `PROT_NONE` 零残留复位。

use crate::corpus::TestCase;
use rustix::mm::{
    Advice, MapFlags, MprotectFlags, ProtFlags, madvise, mmap_anonymous, mprotect, munmap,
};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    io,
    ptr::{self, NonNull},
};

pub const CODE_START: u64 = 0x1_0000;
const SCRATCH_BASE: u64 = 0xe000_0000;
const SIB8_CENTER: u64 = 0xe800_0000;
const STACK_32_BASE: u64 = 0xc000_0000;

const GUARD_BYTES: usize = 4 << 30;
pub const WINDOW_BYTES: usize = 32 << 30;
const TOTAL_BYTES: usize = GUARD_BYTES + WINDOW_BYTES + GUARD_BYTES;

pub struct GuestMemory {
    mapping: NonNull<c_void>,
    window_base: u64,
    page_size: u64,
    mapped_ranges: Vec<(u64, usize)>,
    watched_pages: BTreeSet<u64>,
}

impl GuestMemory {
    pub fn new() -> io::Result<Self> {
        let page_size = rustix::param::page_size() as u64;
        // SAFETY: 地址传 null 由内核分配不重叠的 40 GiB 稀疏 `PROT_NONE` 保留区。
        let raw = unsafe {
            mmap_anonymous(
                ptr::null_mut(),
                TOTAL_BYTES,
                ProtFlags::empty(),
                MapFlags::PRIVATE | MapFlags::NORESERVE,
            )
        }?;
        let mapping = NonNull::new(raw).ok_or_else(|| io::Error::other("mmap returned null"))?;
        let window_base = (mapping.as_ptr().addr() + GUARD_BYTES) as u64;
        Ok(Self {
            mapping,
            window_base,
            page_size,
            mapped_ranges: Vec::new(),
            watched_pages: BTreeSet::new(),
        })
    }

    pub fn base(&self) -> u64 {
        self.window_base
    }

    pub fn page_size(&self) -> u64 {
        self.page_size
    }

    /// 映射 FEX `HarnessHelpers.h` 约定的全部固定页与用例 `MemoryRegions`/`MemoryData`。
    pub fn setup_case(&mut self, case: &TestCase, code: &[u8]) -> io::Result<()> {
        let page = self.page_size;
        self.activate_range(SCRATCH_BASE, (page * 10) as usize)?;
        self.activate_range(SIB8_CENTER - page, (page * 2) as usize)?;
        let code_len = code.len().max(1).next_multiple_of(page as usize);
        self.activate_range(CODE_START, code_len)?;
        self.write_bytes(CODE_START, code)?;

        for &[addr, size] in &case.memory_regions {
            if size == 0 {
                continue;
            }
            let start = addr & !(page - 1);
            let end = addr
                .checked_add(size)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "region overflow"))?
                .next_multiple_of(page);
            self.activate_range(start, (end - start) as usize)?;
        }
        if !case.is_64bit {
            let stack_len = case.stack_size.max(page).next_multiple_of(page) as usize;
            self.activate_range(STACK_32_BASE, stack_len)?;
        }
        for (addr, data) in case.decoded_memory_data()? {
            if !data.is_empty() {
                self.write_bytes(addr, &data)?;
            }
        }
        Ok(())
    }

    /// 清除本用例触碰的全部稀疏页，恢复为 `PROT_NONE` 零页状态。
    pub fn reset(&mut self) -> io::Result<()> {
        self.watched_pages.clear();
        for (start, len) in std::mem::take(&mut self.mapped_ranges) {
            let ptr = self.host_ptr(start, len)?;
            // SAFETY: `[ptr, ptr + len)` 为本对象持有的私有匿名页，无外部引用且执行已停止。
            unsafe {
                mprotect(ptr, len, MprotectFlags::READ | MprotectFlags::WRITE)?;
                madvise(ptr, len, Advice::LinuxDontNeed)?;
                mprotect(ptr, len, MprotectFlags::empty())?;
            }
        }
        Ok(())
    }

    pub fn activate_range(&mut self, guest_start: u64, len: usize) -> io::Result<()> {
        let aligned_start = guest_start & !(self.page_size - 1);
        let aligned_end = guest_start
            .checked_add(len as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "guest range overflow"))?
            .next_multiple_of(self.page_size);
        let aligned_len = (aligned_end - aligned_start) as usize;
        let ptr = self.host_ptr(aligned_start, aligned_len)?;
        // SAFETY: 位于 32 GiB 独占稀疏窗口内且按宿主页对齐，执行当前已暂停。
        unsafe {
            mprotect(ptr, aligned_len, MprotectFlags::READ | MprotectFlags::WRITE)?;
        }
        self.mapped_ranges.push((aligned_start, aligned_len));
        Ok(())
    }

    pub fn watch_code_page(&mut self, page: u64) -> io::Result<()> {
        let page = page & !(self.page_size - 1);
        if self.watched_pages.insert(page) {
            let ptr = self.host_ptr(page, self.page_size as usize)?;
            // SAFETY: 页已激活且执行已停止；切为只读以捕获自修改写故障。
            unsafe {
                mprotect(ptr, self.page_size as usize, MprotectFlags::READ)?;
            }
        }
        Ok(())
    }

    pub fn unwatch_code_page(&mut self, page: u64) -> io::Result<()> {
        let page = page & !(self.page_size - 1);
        if self.watched_pages.remove(&page) {
            let ptr = self.host_ptr(page, self.page_size as usize)?;
            // SAFETY: 页已激活且执行已停止；恢复可写以允许单步执行自修改 store。
            unsafe {
                mprotect(
                    ptr,
                    self.page_size as usize,
                    MprotectFlags::READ | MprotectFlags::WRITE,
                )?;
            }
        }
        Ok(())
    }

    pub fn is_watched_code(&self, guest_addr: u64) -> bool {
        let page = guest_addr & !(self.page_size - 1);
        self.watched_pages.contains(&page)
    }

    pub fn is_mapped(&self, guest_addr: u64) -> bool {
        self.mapped_ranges
            .iter()
            .any(|&(start, len)| guest_addr >= start && guest_addr < start + len as u64)
    }

    pub fn write_bytes(&self, guest_addr: u64, bytes: &[u8]) -> io::Result<()> {
        let ptr = self.host_ptr(guest_addr, bytes.len())?.cast::<u8>();
        // SAFETY: 目标区间已激活为可写且执行已停止，`bytes` 与 guest 窗口不重叠。
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        }
        Ok(())
    }

    /// 读取从 `guest_addr` 起的连续已映射字节（最多 `max_len` 字节，不跨越未映射空洞）。
    pub fn read_mapped_prefix(&self, guest_addr: u64, max_len: usize) -> Vec<u8> {
        let mut avail = 0usize;
        let mut cursor = guest_addr;
        while avail < max_len {
            let Some((_, end)) = self
                .mapped_ranges
                .iter()
                .map(|&(s, l)| (s, s + l as u64))
                .find(|&(s, e)| cursor >= s && cursor < e)
            else {
                break;
            };
            let chunk = ((end - cursor) as usize).min(max_len - avail);
            avail += chunk;
            cursor += chunk as u64;
        }
        if avail == 0 {
            return Vec::new();
        }
        let Ok(ptr) = self.host_ptr(guest_addr, avail) else {
            return Vec::new();
        };
        let mut buf = vec![0u8; avail];
        // SAFETY: `[guest_addr, guest_addr + avail)` 全部位于已激活可读区间内且执行已停止。
        unsafe {
            ptr::copy_nonoverlapping(ptr.cast::<u8>(), buf.as_mut_ptr(), avail);
        }
        buf
    }

    pub fn read_u8(&self, guest_addr: u64) -> Option<u8> {
        if !self.is_mapped(guest_addr) {
            return None;
        }
        let ptr = self.host_ptr(guest_addr, 1).ok()?.cast::<u8>();
        // SAFETY: `guest_addr` 已验证在激活可读区间内且执行已停止。
        Some(unsafe { ptr.read() })
    }

    fn host_ptr(&self, guest_addr: u64, len: usize) -> io::Result<*mut c_void> {
        let end = guest_addr
            .checked_add(len as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "guest address overflow"))?;
        if end > WINDOW_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("guest range [{guest_addr:#x}, {end:#x}) exceeds 32 GiB window"),
            ));
        }
        Ok((self.window_base + guest_addr) as usize as *mut c_void)
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: 独占 40 GiB 映射在析构时一次性解除，此时无任何活跃执行。
        unsafe {
            let _ = munmap(self.mapping.as_ptr(), TOTAL_BYTES);
        }
    }
}
