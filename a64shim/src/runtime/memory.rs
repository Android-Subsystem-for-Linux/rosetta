//! 宿主地址投影和映射簿。guest 映射保持逻辑 G,上游 stub 区使用
//! 独立私有投影;映射结果返回 sentry 时仍为原请求的逻辑地址。
#![forbid(unsafe_code)]

use crate::{
    abi::{
        GuestPc, HostAddress,
        shm::{Queue, Region},
    },
    runtime::{
        bootstrap::Bootstrap,
        sys::{self, GuestWindow},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    os::fd::OwnedFd,
    sync::{Arc, Weak},
};

#[derive(Clone)]
struct Mapping {
    start: u64,
    length: u64,
    offset: u64,
    protection: u64,
    fd: Option<Arc<OwnedFd>>,
}
impl Mapping {
    fn end(&self) -> u64 {
        self.start + self.length
    }
}

pub struct Memory {
    config: Bootstrap,
    window: GuestWindow,
    private: Arc<Region>,
    file: Arc<OwnedFd>,
    courier: Arc<OwnedFd>,
    mappings: BTreeMap<u64, Mapping>,
    files: BTreeMap<(u64, u64), Weak<OwnedFd>>,
    protected: BTreeSet<u64>,
    dirty_code: BTreeSet<u64>,
    protection_checked: BTreeSet<u64>,
    source_buffer: Vec<u32>,
    source_protection_current: bool,
    source_address_revision: Option<u64>,
    source_addresses: Vec<HostAddress>,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("源码在并发发布期间改变")]
    Changed,
    #[error("guest 取指页面不存在")]
    Missing,
    #[error("guest 取指页面没有执行权限")]
    Protection,
    #[error("guest 指令未对齐")]
    Alignment,
    #[error("guest 取指: {0}")]
    Io(#[from] std::io::Error),
}

impl Memory {
    pub fn new(
        config: Bootstrap,
        window: GuestWindow,
        file: Arc<OwnedFd>,
        courier: Arc<OwnedFd>,
    ) -> Result<Self, std::io::Error> {
        let private = Region::anonymous((config.stub_end - config.stub_start) as usize)
            .map_err(std::io::Error::from)?;
        let identity = sys::file_identity(&file)?;
        let files = BTreeMap::from([(identity, Arc::downgrade(&file))]);
        Ok(Self {
            config,
            window,
            private,
            file,
            courier,
            mappings: BTreeMap::new(),
            files,
            protected: BTreeSet::new(),
            dirty_code: BTreeSet::new(),
            protection_checked: BTreeSet::new(),
            source_buffer: Vec::new(),
            source_protection_current: false,
            source_address_revision: None,
            source_addresses: Vec::new(),
        })
    }
    fn native_protection(protection: u64) -> u64 {
        protection & !(libc::PROT_EXEC as u64)
    }

    pub fn window(&self) -> GuestWindow {
        self.window
    }
    /// 上游清理非 stub 全空间；只有投影内的范围有实际映射。
    /// 返回执行端内部需要撤销的区间，不改变 sentry 的请求与代码。
    pub fn projected_unmap_length(&self, start: u64, length: u64) -> u64 {
        if start < self.window.capacity {
            length.min(self.window.capacity - start)
        } else if start >= self.config.stub_start && start < self.config.stub_end {
            length.min(self.config.stub_end - start)
        } else {
            0
        }
    }
    pub fn private_view(&self, logical: u64, length: usize) -> Result<Arc<Region>, &'static str> {
        let offset = logical
            .checked_sub(self.config.stub_start)
            .ok_or("不是 stub 私有地址")?;
        Region::view(Arc::clone(&self.private), offset as usize, length)
    }
    fn native(&self, address: u64, length: u64) -> Option<HostAddress> {
        let end = address.checked_add(length)?;
        if address >= self.config.stub_start && end <= self.config.stub_end {
            Some(HostAddress(
                self.private.address().0 + address - self.config.stub_start,
            ))
        } else if end <= self.window.capacity {
            Some(self.window.native(address))
        } else {
            None
        }
    }
    pub fn map(&mut self, args: [u64; 6]) -> i64 {
        self.protection_checked.clear();
        self.source_protection_current = false; self.source_address_revision = None;
        let [logical, length, protection, flags, fd_id, offset] = args;
        // S4 在发布请求前已发送这一份 FD。失败请求也必须消费它,
        // 否则有序通道会把旧 FD 交给下一次 mmap。
        let delivered = if flags & libc::MAP_ANONYMOUS as u64 == 0
            && fd_id != self.config.memory_file_id as u64
        {
            match sys::receive_fd(&self.courier) {
                Ok(fd) => Some(fd),
                Err(error) => return -i64::from(error.raw_os_error().unwrap_or(libc::EIO)),
            }
        } else {
            None
        };
        if logical & 4095 != 0
            || length == 0
            || length & 4095 != 0
            || flags & libc::MAP_FIXED as u64 == 0
        {
            return -i64::from(libc::EINVAL);
        }
        let Some(native) = self.native(logical, length) else {
            return -i64::from(libc::ENOMEM);
        };
        let fd = if flags & libc::MAP_ANONYMOUS as u64 != 0 {
            None
        } else if fd_id == self.config.memory_file_id as u64 {
            Some(Arc::clone(&self.file))
        } else {
            let fd = delivered.expect("文件 mmap 已接收有序 FD");
            let identity = match sys::file_identity(&fd) {
                Ok(identity) => identity,
                Err(error) => return -i64::from(error.raw_os_error().unwrap_or(libc::EIO)),
            };
            let shared = if let Some(existing) = self.files.get(&identity).and_then(Weak::upgrade) {
                existing
            } else {
                let shared = Arc::new(fd);
                self.files.insert(identity, Arc::downgrade(&shared));
                shared
            };
            Some(shared)
        };
        // guest EXEC 由取指/映射簿检查;宿主只执行 arena 的翻译代码。
        // 源码 FD 只需要数据映射权限,isolated 也无须原文件 execute 权限。
        let mapped = sys::map_at(native, length, Self::native_protection(protection), flags, fd.as_deref(), offset);
        if mapped != native.0 as i64 {
            drop(fd);
            self.prune_files();
            return mapped;
        }
        self.remove_range(logical, length);
        self.mappings.insert(
            logical,
            Mapping {
                start: logical,
                length,
                offset,
                protection,
                fd,
            },
        );
        self.prune_files();
        logical as i64
    }
    pub fn unmap(&mut self, start: u64, length: u64) -> i64 {
        self.protection_checked.clear();
        self.source_protection_current = false; self.source_address_revision = None;
        if start & 4095 != 0 || length & 4095 != 0 {
            return -i64::from(libc::EINVAL);
        }
        // 上游 unmap(非 stub 全空间)只投影到 guest 窗口,不触及 ART/Go。
        let result = if start < self.window.capacity {
            self.window.unmap(start, length)
        } else if start >= self.config.stub_start
            && start.saturating_add(length) <= self.config.stub_end
        {
            let address = self.native(start, length).expect("私有地址已经验证");
            let mapped = sys::map_at(
                address,
                length,
                libc::PROT_NONE as u64,
                (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED) as u64,
                None,
                0,
            );
            if mapped == address.0 as i64 {
                0
            } else {
                mapped
            }
        } else {
            0
        };
        if result == 0 {
            self.remove_range(start, length);
            self.prune_files();
        }
        result
    }
    pub fn protect(&mut self, start: u64, length: u64, protection: u64) -> i64 {
        self.protection_checked.clear();
        self.source_protection_current = false; self.source_address_revision = None;
        let Some(native) = self.native(start, length) else {
            return -i64::from(libc::ENOMEM);
        };
        let result = sys::protect(native, length, Self::native_protection(protection));
        if result != 0 {
            return result;
        }
        let old: Vec<Mapping> = self.overlapping(start, length).cloned().collect();
        self.remove_range(start, length);
        for mut mapping in old {
            let lo = mapping.start.max(start);
            let hi = mapping.end().min(start + length);
            mapping.offset += lo - mapping.start;
            mapping.start = lo;
            mapping.length = hi - lo;
            mapping.protection = protection;
            self.mappings.insert(lo, mapping);
        }
        self.prune_files();
        0
    }
    fn prune_files(&mut self) {
        // 已解除的 backing 不再需要身份索引。Weak 本身也持有 Arc
        // 控制块,不能把历史上每个文件永久留给长时间运行的 worker。
        self.files.retain(|_, file| file.strong_count() != 0);
    }

    /// 原 guest 权限不变。临时保护同 backing 的可写别名,失败的页
    /// 保留在校验路径,不能把 mprotect 失败当成 guest 权限错误。
    pub fn protect_code(&mut self, pc: u64, bytes: u64, index: &crate::arena::mem::ProtectedPages) -> Result<(), std::io::Error> {
        let range = super::source::page_range(pc, bytes).ok_or_else(|| std::io::Error::other("代码保护范围溢出"))?;
        if range.is_empty() { return Ok(()); }
        if range.clone().step_by(4096).all(|page| self.protection_checked.contains(&page)) { return Ok(()); }
        let aliases = self.aliases(range.start, range.end - range.start);
        for (address, bytes) in aliases {
            let end = address.saturating_add(bytes).saturating_add(4095) & !4095;
            for page in (address & !4095..end).step_by(4096) {
                if self.protected.contains(&page) || self.dirty_code.contains(&page) { continue; }
                let Some(mapping) = self.mappings.range(..=page).next_back().map(|(_, map)| map).filter(|map| map.end() > page) else { continue; };
                if mapping.protection & libc::PROT_WRITE as u64 == 0 { continue; }
                index.set(page, true).map_err(std::io::Error::other)?;
                let result = sys::protect(self.window.native(page), 4096, Self::native_protection(mapping.protection & !(libc::PROT_WRITE as u64)));
                if result == 0 { self.protected.insert(page); }
                else {
                    index.set(page, false).map_err(std::io::Error::other)?;
                    self.dirty_code.insert(page);
                }
            }
        }
        self.protection_checked.extend(range.step_by(4096));
        Ok(())
    }

    pub fn clear_code_protection(&mut self, start: u64, bytes: u64, index: &crate::arena::mem::ProtectedPages) -> Result<(), std::io::Error> {
        self.protection_checked.clear();
        self.source_protection_current = false; self.source_address_revision = None;
        let range = super::source::page_range(start, bytes).ok_or_else(|| std::io::Error::other("解除代码保护范围溢出"))?;
        let pages: Vec<u64> = self.protected.range(range).copied().collect();
        for page in pages {
            let mapping = self.mappings.range(..=page).next_back().map(|(_, map)| map).filter(|map| map.end() > page).ok_or_else(|| std::io::Error::other("受保护页缺少原映射"))?;
            let result = sys::protect(self.window.native(page), 4096, Self::native_protection(mapping.protection));
            if result != 0 { return Err(std::io::Error::from_raw_os_error(-result as i32)); }
            self.protected.remove(&page);
            index.set(page, false).map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    pub fn code_write_fault(&mut self, address: u64, index: &crate::arena::mem::ProtectedPages) -> Result<Vec<(u64, u64)>, std::io::Error> {
        let page = address & !4095;
        let aliases = self.aliases(page, 4096);
        // 另一故障线程或映射操作可能已撤掉保护。信号入口捕获的
        // 标记仍有效,重试原指令即可再次取得当前真实权限的语义。
        if !self.protected.contains(&page) { return Ok(aliases); }
        for (start, length) in &aliases {
            self.clear_code_protection(*start, *length, index)?;
            let end = start.saturating_add(*length).saturating_add(4095) & !4095;
            self.dirty_code.extend((start & !4095..end).step_by(4096));
        }
        Ok(aliases)
    }

    pub fn finish_code_write(&mut self, start: u64, length: u64) {
        let Some(range) = super::source::page_range(start, length) else { return; };
        let pages: Vec<u64> = self.dirty_code.range(range).copied().collect();
        for page in pages { self.dirty_code.remove(&page); }
    }
    pub fn requires_source_check(&self, start: u64, length: u64) -> bool {
        // 无 dirty 页时任何 backing 别名都不可能命中。避免正常扫描
        // 对每个契约块重复遍历全部映射;Memory 锁保护同一份集合。
        if length == 0 || self.dirty_code.is_empty() { return false; }
        self.aliases(start, length).into_iter().any(|(address, bytes)| {
            let end = address.saturating_add(bytes).saturating_add(4095) & !4095;
            self.dirty_code.range(address & !4095..end).next().is_some()
        })
    }
    pub fn has_dirty_code(&self) -> bool { !self.dirty_code.is_empty() }
    pub fn sources_need_protection(&self) -> bool { !self.source_protection_current }
    pub fn sources_protected(&mut self) { self.source_protection_current = true; }
    pub fn source_projection(&mut self, pages: &[GuestPc], revision: Option<u64>) -> Option<Vec<HostAddress>> {
        if revision.is_some() && self.source_address_revision == revision { return Some(self.source_addresses.clone()); }
        let addresses: Option<Vec<_>> = pages.iter().map(|pc| {
            let mapping = self.mappings.range(..=pc.0).next_back()?.1;
            if mapping.end() < pc.0 + 4096 || mapping.fd.is_none()
                || mapping.protection & (libc::PROT_READ | libc::PROT_EXEC) as u64
                    != (libc::PROT_READ | libc::PROT_EXEC) as u64 { return None; }
            self.native(pc.0, 4096)
        }).collect();
        let addresses = addresses?;
        if revision.is_some() { self.source_addresses = addresses.clone(); self.source_address_revision = revision; }
        Some(addresses)
    }
    pub fn read_native_sources(&mut self, pages: &[GuestPc], revision: Option<u64>) -> Option<&[u32]> {
        if revision.is_some() && self.source_address_revision == revision {
            return if sys::native_source_pages(&self.source_addresses, &mut self.source_buffer) {
                Some(&self.source_buffer)
            } else { None };
        }
        let addresses: Option<Vec<_>> = pages.iter().map(|pc| {
            let mapping = self.mappings.range(..=pc.0).next_back()?.1;
            if mapping.end() < pc.0 + 4096 || mapping.fd.is_none()
                || mapping.protection & (libc::PROT_READ | libc::PROT_EXEC) as u64
                    != (libc::PROT_READ | libc::PROT_EXEC) as u64 {
                log::info!("source native scan rejected pc={:#x} start={:#x} end={:#x} prot={} fd={}",
                    pc.0, mapping.start, mapping.end(), mapping.protection, mapping.fd.is_some());
                return None;
            }
            self.native(pc.0, 4096)
        }).collect();
        let addresses = addresses?;
        if revision.is_some() {
            self.source_addresses = addresses;
            self.source_address_revision = revision;
            if sys::native_source_pages(&self.source_addresses, &mut self.source_buffer) { return Some(&self.source_buffer); }
            return None;
        }
        if sys::native_source_pages(&addresses, &mut self.source_buffer) {
            Some(&self.source_buffer)
        } else { None }
    }
    /// 观察读取只预读当前可执行映射,不能跨权限/FD 边界误作同一文件。
    pub fn fetch_contiguous(&self, pc: GuestPc, maximum_words: usize) -> Result<Vec<u32>, FetchError> {
        let words = self.mappings.range(..=pc.0).next_back()
            .map(|(_, mapping)| ((mapping.end().saturating_sub(pc.0) / 4) as usize).min(maximum_words))
            .unwrap_or(0);
        self.fetch(pc, words)
    }
    #[cfg(feature = "probe")]
    pub fn file_count(&self) -> usize {
        self.files.len()
    }
    fn overlapping(&self, start: u64, length: u64) -> impl Iterator<Item = &Mapping> {
        let end = start.saturating_add(length);
        self.mappings
            .values()
            .filter(move |mapping| mapping.start < end && mapping.end() > start)
    }
    /// 同一 backing 文件区间可能映射到多个逻辑地址。IC 或映射权限
    /// 改变不能只撤销调用者所用的那个别名。
    pub fn aliases(&self, start: u64, length: u64) -> Vec<(u64, u64)> {
        let mut ranges = vec![(start, length)];
        let end = start.saturating_add(length);
        for source in self.overlapping(start, length) {
            let Some(file) = &source.fd else {
                continue;
            };
            let lo = source.start.max(start);
            let hi = source.end().min(end);
            let file_lo = source.offset + lo - source.start;
            let file_hi = source.offset + hi - source.start;
            for alias in self.mappings.values() {
                if alias.start >= self.window.capacity
                    || alias
                        .fd
                        .as_ref()
                        .is_none_or(|other| !Arc::ptr_eq(file, other))
                {
                    continue;
                }
                let first = file_lo.max(alias.offset);
                let last = file_hi.min(alias.offset.saturating_add(alias.length));
                if first < last {
                    ranges.push((alias.start + first - alias.offset, last - first));
                }
            }
        }
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (start, length) in ranges {
            if let Some((previous, bytes)) = merged.last_mut() {
                let end = previous.saturating_add(*bytes);
                if start <= end {
                    *bytes = end.max(start.saturating_add(length)) - *previous;
                    continue;
                }
            }
            merged.push((start, length));
        }
        merged
    }
    fn remove_range(&mut self, start: u64, length: u64) {
        let end = start.saturating_add(length);
        let old: Vec<Mapping> = self.overlapping(start, length).cloned().collect();
        for mapping in old {
            self.mappings.remove(&mapping.start);
            if mapping.start < start {
                let mut left = mapping.clone();
                left.length = start - left.start;
                self.mappings.insert(left.start, left);
            }
            if mapping.end() > end {
                let mut right = mapping.clone();
                right.offset += end - right.start;
                right.length = right.end() - end;
                right.start = end;
                self.mappings.insert(end, right);
            }
        }
    }
    pub fn queue(&self) -> Result<Arc<Queue>, &'static str> {
        for (address, bytes) in [
            (
                self.config.context_queue,
                crate::abi::shm::QUEUE_BYTES as u64,
            ),
            (
                self.config.context_region,
                crate::abi::shm::CONTEXT_BYTES as u64,
            ),
            (self.config.spinning_queue, 4096),
        ] {
            if !self
                .mappings
                .values()
                .any(|map| map.start <= address && map.end() >= address + bytes)
            {
                return Err("共享协议区尚未完成映射");
            }
        }
        Queue::new(
            self.private_view(self.config.context_queue, crate::abi::shm::QUEUE_BYTES)?,
            self.private_view(self.config.context_region, crate::abi::shm::CONTEXT_BYTES)?,
            self.private_view(self.config.spinning_queue, 4096)?,
            self.config.deep_sleep_ticks,
        )
    }
    pub fn fetch(&self, pc: GuestPc, maximum_words: usize) -> Result<Vec<u32>, FetchError> {
        if pc.0 & 3 != 0 {
            return Err(FetchError::Alignment);
        }
        let mapping = self
            .mappings
            .range(..=pc.0)
            .next_back()
            .map(|(_, map)| map)
            .filter(|map| map.end() > pc.0)
            .ok_or(FetchError::Missing)?;
        if mapping.protection & libc::PROT_EXEC as u64 == 0 {
            return Err(FetchError::Protection);
        }
        let fd = mapping.fd.as_ref().ok_or(FetchError::Missing)?;
        let _ = fd;
        let mut words = Vec::with_capacity(maximum_words);
        let mut address = pc.0;
        while words.len() < maximum_words {
            let Some(mapping) = self
                .mappings
                .range(..=address)
                .next_back()
                .map(|(_, map)| map)
                .filter(|map| map.end() > address && map.protection & libc::PROT_EXEC as u64 != 0)
            else {
                break;
            };
            let Some(fd) = mapping.fd.as_ref() else {
                break;
            };
            let bytes = (mapping.end() - address)
                .min((maximum_words - words.len()) as u64 * 4) as usize;
            let mut input = vec![0u8; bytes];
            let native = if mapping.protection & libc::PROT_READ as u64 != 0 {
                self.native(address, bytes as u64).and_then(|native| sys::native_bytes(native, &mut input).ok())
            } else { None };
            let read =
                match native.filter(|read| *read == bytes).map_or_else(
                    || sys::file_bytes(fd, mapping.offset + address - mapping.start, &mut input), Ok) {
                    Ok(read) => read,
                    Err(error) if !words.is_empty() => {
                        log::debug!("取指预读在下一页终止: {error}");
                        break;
                    }
                    Err(error) => return Err(error.into()),
                };
            if read < 4 {
                break;
            }
            words.extend(
                input[..read & !3]
                    .chunks_exact(4)
                    .map(|word| u32::from_le_bytes(word.try_into().expect("完整指令"))),
            );
            address += (read & !3) as u64;
            if read < bytes {
                break;
            }
        }
        if words.is_empty() {
            return Err(FetchError::Missing);
        }
        Ok(words)
    }
}
