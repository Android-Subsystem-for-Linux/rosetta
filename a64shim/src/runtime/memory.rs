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
        files::{FileResource, Table},
        sys::{self, GuestWindow},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone)]
struct Mapping {
    start: u64,
    length: u64,
    offset: u64,
    protection: u64,
    file: Option<Arc<FileResource>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;

    #[test]
    fn source_comparison_covers_chunks_mappings_permissions_and_truncation() {
        let path = std::env::temp_dir().join(format!(
            "rosetta-source-{}-{}",
            sys::pid(),
            sys::native_tid()
        ));
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        fs::remove_file(path).unwrap();
        let words: Vec<u32> = (0..2048).map(|index| 0x91000400 ^ index).collect();
        for word in &words {
            file.write_all(&word.to_le_bytes()).unwrap();
        }
        let truncation = file.try_clone().unwrap();
        let table = Arc::new(Table::seeded(10, 1, Arc::new(file.into())).unwrap());
        let mut memory = Memory::new(
            Bootstrap {
                stub_start: 0x100000,
                stub_end: 0x101000,
                ..Bootstrap::default()
            },
            GuestWindow {
                base: HostAddress(0),
                capacity: 0x100000,
            },
            Arc::clone(&table),
        )
        .unwrap();
        for start in [0x1000, 0x2000] {
            memory.mappings.insert(
                start,
                Mapping {
                    start,
                    length: 4096,
                    offset: start - 0x1000,
                    // 仅有 EXEC 时从 backing 读取,不触碰没有投影的测试地址。
                    protection: libc::PROT_EXEC as u64,
                    file: Some(table.get(10).unwrap()),
                },
            );
        }
        assert_eq!(memory.fetch(GuestPc(0x1000), words.len()).unwrap(), words);
        assert!(memory.matches(GuestPc(0x1000), &words).unwrap());
        let mut changed = words.clone();
        changed[1024] ^= 1;
        assert!(!memory.matches(GuestPc(0x1000), &changed).unwrap());
        assert!(matches!(
            memory.matches(GuestPc(0x1001), &words),
            Err(FetchError::Alignment)
        ));
        memory.mappings.get_mut(&0x2000).unwrap().protection = libc::PROT_READ as u64;
        assert!(!memory.matches(GuestPc(0x1000), &words).unwrap());
        assert!(matches!(
            memory.matches(GuestPc(0x2000), &words[1024..]),
            Err(FetchError::Protection)
        ));
        assert_eq!(
            memory.fetch(GuestPc(0x1000), words.len()).unwrap(),
            words[..1024]
        );
        memory.mappings.get_mut(&0x2000).unwrap().protection = libc::PROT_EXEC as u64;
        truncation.set_len(4099).unwrap();
        assert!(!memory.matches(GuestPc(0x1000), &words).unwrap());
        assert_eq!(
            memory.fetch(GuestPc(0x1000), words.len()).unwrap(),
            words[..1024]
        );
        truncation.set_len(0).unwrap();
        assert!(!memory.matches(GuestPc(0x1000), &words).unwrap());
        assert!(matches!(
            memory.fetch(GuestPc(0x1000), words.len()),
            Err(FetchError::Missing)
        ));
    }

    #[test]
    fn failed_reprotection_keeps_checks_and_guest_write_permissions() {
        let table = Arc::new(
            Table::seeded(10, 1, Arc::new(File::open("/dev/null").unwrap().into())).unwrap(),
        );
        let mut memory = Memory::new(
            Bootstrap {
                stub_start: 0x100000,
                stub_end: 0x101000,
                ..Bootstrap::default()
            },
            GuestWindow {
                base: HostAddress(0),
                capacity: 0x100000,
            },
            table,
        )
        .unwrap();
        // 地址 0 没有宿主映射,真实 mprotect 必须失败。
        memory.mappings.insert(
            0,
            Mapping {
                start: 0,
                length: 4096,
                offset: 0,
                protection: 7,
                file: None,
            },
        );
        memory.dirty_code.insert(0);
        let cache = crate::arena::lifecycle::ExecutableCache::new(1 << 20).unwrap();
        assert!(
            memory
                .reprotect_code(std::iter::once((0, 4096)), cache.protected())
                .unwrap()
                .is_none()
        );
        assert!(memory.requires_source_check(0, 4096));
        assert_eq!(memory.mappings[&0].protection, 7);
        assert!(!cache.protected().contains(0));
        assert!(!memory.protected.contains(&0));
        // 可变状态下的“已检查”不表示保护成功。无旧译码的发布
        // 指令清除可变状态后,下次保护必须真正重试宿主 mprotect。
        memory.protect_code(0, 4096, cache.protected()).unwrap();
        assert!(memory.protection_checked.contains(&0));
        memory.finish_code_write(0, 4096);
        assert!(!memory.protection_checked.contains(&0));
        memory.protect_code(0, 4096, cache.protected()).unwrap();
        assert!(memory.requires_source_check(0, 4096));
    }

    #[test]
    fn distinct_read_only_and_read_write_descriptors_share_code_aliases() {
        let path = std::env::temp_dir().join(format!(
            "rosetta-alias-{}-{}",
            sys::pid(),
            sys::native_tid()
        ));
        let writable = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let readonly = File::open(&path).unwrap();
        fs::remove_file(path).unwrap();
        let table = Arc::new(Table::seeded(10, 1, Arc::new(writable.into())).unwrap());
        table
            .updated(crate::runtime::files::Update {
                base_revision: 0,
                revision: 1,
                descriptors: vec![(2, 0)],
                upsert: vec![(20, 2)],
                removed: vec![],
                retired: vec![],
                files: vec![readonly.into()],
            })
            .unwrap();
        let rw = table.get(10).unwrap();
        let ro = table.get(20).unwrap();
        assert!(!Arc::ptr_eq(&rw, &ro));
        assert_eq!(rw.identity, ro.identity);
        let mut memory = Memory::new(
            Bootstrap {
                stub_start: 0x100000,
                stub_end: 0x101000,
                ..Bootstrap::default()
            },
            GuestWindow {
                base: HostAddress(0),
                capacity: 0x100000,
            },
            table,
        )
        .unwrap();
        for (start, length, offset, file) in [(0x1000, 8192, 0, rw), (0x8000, 4096, 4096, ro)] {
            memory.mappings.insert(
                start,
                Mapping {
                    start,
                    length,
                    offset,
                    protection: libc::PROT_READ as u64,
                    file: Some(file),
                },
            );
        }
        assert_eq!(
            memory.aliases(0x2000, 4096),
            [(0x2000, 4096), (0x8000, 4096)]
        );
        memory.mark_code_mutable(0x8000, 4096);
        assert!(memory.dirty_code.contains(&0x2000));
        memory.finish_code_write(0x2000, 4096);
        assert!(memory.requires_source_check(0x2000, 4096));
        memory.remove_range(0x8000, 2048);
        assert_eq!(
            memory.aliases(0x2000, 4096),
            [(0x2000, 4096), (0x8800, 2048)]
        );
        memory.remove_range(0x8800, 2048);
        assert_eq!(memory.aliases(0x2000, 4096), [(0x2000, 4096)]);
        assert!(!memory.requires_source_check(0x2000, 4096));
    }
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
    files: Arc<Table>,
    mappings: BTreeMap<u64, Mapping>,
    protected: BTreeSet<u64>,
    dirty_code: BTreeSet<u64>,
    protection_checked: BTreeSet<u64>,
    // 仅用作缓存分组身份;不保存源码快照,也没有周期观察者。
    cache_groups: BTreeMap<u64, (u128, usize)>,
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
    fn page_range(start: u64, bytes: u64) -> Option<std::ops::Range<u64>> {
        if bytes == 0 {
            return Some(start & !4095..start & !4095);
        }
        let end = start.checked_add(bytes)?;
        let rounded = if end & 4095 == 0 {
            end
        } else {
            end.checked_add(4095)? & !4095
        };
        Some(start & !4095..rounded)
    }
    pub fn new(
        config: Bootstrap,
        window: GuestWindow,
        files: Arc<Table>,
    ) -> Result<Self, std::io::Error> {
        let private = Region::anonymous((config.stub_end - config.stub_start) as usize)
            .map_err(std::io::Error::from)?;
        Ok(Self {
            config,
            window,
            private,
            mappings: BTreeMap::new(),
            files,
            protected: BTreeSet::new(),
            dirty_code: BTreeSet::new(),
            protection_checked: BTreeSet::new(),
            cache_groups: BTreeMap::new(),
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
        let [logical, length, protection, flags, fd_id, offset] = args;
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
        let file = if flags & libc::MAP_ANONYMOUS as u64 != 0 {
            None
        } else {
            match self.files.get(fd_id) {
                Ok(file) => Some(file),
                Err(error) => return -i64::from(error.raw_os_error().unwrap_or(libc::EIO)),
            }
        };
        // guest EXEC 由取指/映射簿检查;宿主只执行 arena 的翻译代码。
        // 源码 FD 只需要数据映射权限，无须原文件 execute 权限。
        let mapped = sys::map_at(
            native,
            length,
            Self::native_protection(protection),
            flags,
            file.as_ref().map(|resource| resource.file.as_ref()),
            offset,
        );
        if mapped != native.0 as i64 {
            drop(file);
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
                file,
            },
        );
        logical as i64
    }
    pub fn unmap(&mut self, start: u64, length: u64) -> i64 {
        self.protection_checked.clear();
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
        }
        result
    }
    pub fn protect(&mut self, start: u64, length: u64, protection: u64) -> i64 {
        self.protection_checked.clear();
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
        0
    }

    /// 原 guest 权限不变。临时保护同 backing 的可写别名,失败的页
    /// 保留在校验路径,不能把 mprotect 失败当成 guest 权限错误。
    pub fn protect_code(
        &mut self,
        pc: u64,
        bytes: u64,
        index: &crate::arena::mem::ProtectedPages,
    ) -> Result<(), std::io::Error> {
        let range =
            Self::page_range(pc, bytes).ok_or_else(|| std::io::Error::other("代码保护范围溢出"))?;
        if range.is_empty() {
            return Ok(());
        }
        if range
            .clone()
            .step_by(4096)
            .all(|page| self.protection_checked.contains(&page))
        {
            return Ok(());
        }
        let aliases = self.aliases(range.start, range.end - range.start);
        for (address, bytes) in aliases {
            let end = address.saturating_add(bytes).saturating_add(4095) & !4095;
            for page in (address & !4095..end).step_by(4096) {
                if self.protected.contains(&page) || self.dirty_code.contains(&page) {
                    continue;
                }
                let Some(mapping) = self
                    .mappings
                    .range(..=page)
                    .next_back()
                    .map(|(_, map)| map)
                    .filter(|map| map.end() > page)
                else {
                    continue;
                };
                if mapping.protection & libc::PROT_WRITE as u64 == 0 {
                    continue;
                }
                index.set(page, true).map_err(std::io::Error::other)?;
                let result = sys::protect(
                    self.window.native(page),
                    4096,
                    Self::native_protection(mapping.protection & !(libc::PROT_WRITE as u64)),
                );
                if result == 0 {
                    self.protected.insert(page);
                } else {
                    index.set(page, false).map_err(std::io::Error::other)?;
                    self.dirty_code.insert(page);
                }
            }
        }
        self.protection_checked.extend(range.step_by(4096));
        Ok(())
    }

    pub fn clear_code_protection(
        &mut self,
        start: u64,
        bytes: u64,
        index: &crate::arena::mem::ProtectedPages,
    ) -> Result<(), std::io::Error> {
        self.protection_checked.clear();
        self.forget_cache_group(start, bytes);
        let range = Self::page_range(start, bytes)
            .ok_or_else(|| std::io::Error::other("解除代码保护范围溢出"))?;
        let pages: Vec<u64> = self.protected.range(range).copied().collect();
        for page in pages {
            let mapping = self
                .mappings
                .range(..=page)
                .next_back()
                .map(|(_, map)| map)
                .filter(|map| map.end() > page)
                .ok_or_else(|| std::io::Error::other("受保护页缺少原映射"))?;
            let result = sys::protect(
                self.window.native(page),
                4096,
                Self::native_protection(mapping.protection),
            );
            if result != 0 {
                return Err(std::io::Error::from_raw_os_error(-result as i32));
            }
            self.protected.remove(&page);
            index.set(page, false).map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    /// 已暂停执行者并持有代码写闸。先保护所有别名,调用者重新取源后
    /// 才能清除 dirty 标记;部分失败仍走源码检查。
    pub fn reprotect_code(
        &mut self,
        sources: impl Iterator<Item = (u64, u64)>,
        index: &crate::arena::mem::ProtectedPages,
    ) -> Result<Option<BTreeSet<u64>>, std::io::Error> {
        let mut pages = BTreeSet::new();
        for (start, bytes) in sources {
            let range = Self::page_range(start, bytes)
                .ok_or_else(|| std::io::Error::other("代码恢复范围溢出"))?;
            for (address, bytes) in self.aliases(range.start, range.end - range.start) {
                pages.extend(
                    Self::page_range(address, bytes)
                        .ok_or_else(|| std::io::Error::other("代码别名范围溢出"))?
                        .step_by(4096),
                );
            }
        }
        let mut complete = true;
        for &page in &pages {
            let Some(mapping) = self
                .mappings
                .range(..=page)
                .next_back()
                .map(|(_, map)| map)
                .filter(|map| map.end() > page)
            else {
                complete = false;
                continue;
            };
            if mapping.protection & libc::PROT_WRITE as u64 == 0 || self.protected.contains(&page) {
                continue;
            }
            index.set(page, true).map_err(std::io::Error::other)?;
            let result = sys::protect(
                self.window.native(page),
                4096,
                Self::native_protection(mapping.protection & !(libc::PROT_WRITE as u64)),
            );
            if result == 0 {
                self.protected.insert(page);
            } else {
                index.set(page, false).map_err(std::io::Error::other)?;
                self.dirty_code.insert(page);
                complete = false;
            }
        }
        Ok(complete.then_some(pages))
    }

    pub fn cache_group(&mut self, pc: GuestPc) -> Result<(u128, usize), FetchError> {
        let page = pc.0 & !4095;
        if let Some(identity) = self.cache_groups.get(&page) {
            return Ok(*identity);
        }
        let words = self.fetch(GuestPc(page), 1024)?;
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let identity = (xxhash_rust::xxh3::xxh3_128(&bytes), words.len());
        self.cache_groups.insert(page, identity);
        Ok(identity)
    }

    pub fn forget_cache_group(&mut self, start: u64, bytes: u64) {
        let Some(range) = Self::page_range(start, bytes) else {
            return;
        };
        let pages: Vec<_> = self
            .cache_groups
            .range(range)
            .map(|(page, _)| *page)
            .collect();
        for page in pages {
            self.cache_groups.remove(&page);
        }
    }

    pub fn code_write_fault(
        &mut self,
        address: u64,
        index: &crate::arena::mem::ProtectedPages,
    ) -> Result<Vec<(u64, u64)>, std::io::Error> {
        let page = address & !4095;
        let aliases = self.aliases(page, 4096);
        // 另一故障线程或映射操作可能已撤掉保护。信号入口捕获的
        // 标记仍有效,重试原指令即可再次取得当前真实权限的语义。
        if !self.protected.contains(&page) {
            return Ok(aliases);
        }
        for (start, length) in &aliases {
            self.clear_code_protection(*start, *length, index)?;
            let end = start.saturating_add(*length).saturating_add(4095) & !4095;
            self.dirty_code.extend((start & !4095..end).step_by(4096));
        }
        Ok(aliases)
    }

    pub fn finish_code_write(&mut self, start: u64, length: u64) {
        let Some(range) = Self::page_range(start, length) else {
            return;
        };
        let pages: Vec<u64> = self.dirty_code.range(range).copied().collect();
        if !pages.is_empty() {
            // 原检查缓存可能记录了“可变页无需保护”。清除可变状态后
            // 必须重新检查,不能把旧缓存误当作保护成功。
            self.protection_checked.clear();
        }
        for page in pages {
            self.dirty_code.remove(&page);
        }
    }
    /// 保护设施失败时仍保留真实 guest 写权限,所有 backing 别名
    /// 均进入已有源码检查策略;调用者先退役不再满足策略的旧译码。
    pub fn mark_code_mutable(&mut self, start: u64, length: u64) {
        for (address, bytes) in self.aliases(start, length) {
            if let Some(range) = Self::page_range(address, bytes) {
                self.dirty_code.extend(range.step_by(4096));
            }
        }
    }
    pub fn requires_source_check(&self, start: u64, length: u64) -> bool {
        // 无 dirty 页时任何 backing 别名都不可能命中。避免入口检查
        // 对每个契约块重复遍历全部映射;Memory 锁保护同一份集合。
        if length == 0 || self.dirty_code.is_empty() {
            return false;
        }
        self.aliases(start, length)
            .into_iter()
            .any(|(address, bytes)| {
                let end = address.saturating_add(bytes).saturating_add(4095) & !4095;
                self.dirty_code.range(address & !4095..end).next().is_some()
            })
    }
    #[cfg(feature = "probe")]
    pub fn file_count(&self) -> usize {
        self.files.count()
    }
    fn overlapping(&self, start: u64, length: u64) -> impl Iterator<Item = &Mapping> {
        let end = start.saturating_add(length);
        // 映射互不重叠;最多只有 start 之前的最后一项覆盖起点。
        let first = self
            .mappings
            .range(..=start)
            .next_back()
            .filter(|(_, mapping)| mapping.end() > start)
            .map_or(start, |(address, _)| *address);
        self.mappings
            .range(first..end)
            .map(|(_, mapping)| mapping)
            .filter(move |mapping| length != 0 && mapping.end() > start)
    }
    /// 同一 backing 文件区间可能映射到多个逻辑地址。IC 或映射权限
    /// 改变不能只撤销调用者所用的那个别名。
    pub fn aliases(&self, start: u64, length: u64) -> Vec<(u64, u64)> {
        let mut ranges = vec![(start, length)];
        let end = start.saturating_add(length);
        for source in self.overlapping(start, length) {
            let Some(file) = &source.file else {
                continue;
            };
            let lo = source.start.max(start);
            let hi = source.end().min(end);
            let file_lo = source.offset + lo - source.start;
            let file_hi = source.offset + hi - source.start;
            for alias in self.mappings.values() {
                if alias.start >= self.window.capacity
                    || alias
                        .file
                        .as_ref()
                        .is_none_or(|other| file.identity != other.identity)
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
        let mut words = Vec::with_capacity(maximum_words);
        let mut input = [0u8; 1024];
        let mut address = pc.0;
        while words.len() < maximum_words {
            let bytes = input.len().min((maximum_words - words.len()) * 4);
            let (read, requested) = match self.source_bytes(address, &mut input[..bytes]) {
                Ok(read) => read,
                Err(error) if !words.is_empty() => {
                    log::debug!("取指预读在下一页终止: {error}");
                    break;
                }
                Err(error) => return Err(error),
            };
            if read < 4 {
                break;
            }
            words.extend(
                input[..read & !3]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|word| u32::from_le_bytes(*word)),
            );
            address += (read & !3) as u64;
            if read < requested {
                break;
            }
        }
        if words.is_empty() {
            return Err(FetchError::Missing);
        }
        Ok(words)
    }
    /// 核对全部实际指令字,不构造临时 Vec。读取仍使用与编译取指相同的
    /// 权限、映射和故障回退;中途缺页或短读只能判为不匹配。
    pub fn matches(&self, pc: GuestPc, words: &[u32]) -> Result<bool, FetchError> {
        if pc.0 & 3 != 0 {
            return Err(FetchError::Alignment);
        }
        if words.is_empty() {
            return Err(FetchError::Missing);
        }
        let mut input = [0u8; 1024];
        let mut checked = 0;
        while checked < words.len() {
            let bytes = input.len().min((words.len() - checked) * 4);
            let (read, requested) =
                match self.source_bytes(pc.0 + checked as u64 * 4, &mut input[..bytes]) {
                    Ok(read) => read,
                    Err(_) if checked != 0 => return Ok(false),
                    Err(error) => return Err(error),
                };
            if read < requested || read < 4 || read & 3 != 0 {
                return Ok(false);
            }
            let count = read / 4;
            if input[..read]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(&words[checked..checked + count])
                .any(|(current, expected)| *current != expected.to_le_bytes())
            {
                return Ok(false);
            }
            checked += count;
        }
        Ok(true)
    }
    fn source_bytes(&self, address: u64, input: &mut [u8]) -> Result<(usize, usize), FetchError> {
        let mapping = self
            .mappings
            .range(..=address)
            .next_back()
            .map(|(_, map)| map)
            .filter(|map| map.end() > address)
            .ok_or(FetchError::Missing)?;
        if mapping.protection & libc::PROT_EXEC as u64 == 0 {
            return Err(FetchError::Protection);
        }
        let fd = mapping.file.as_ref().ok_or(FetchError::Missing)?;
        let bytes = input.len().min((mapping.end() - address) as usize);
        let input = &mut input[..bytes];
        let native = if mapping.protection & libc::PROT_READ as u64 != 0 {
            self.native(address, bytes as u64)
                .and_then(|native| sys::native_bytes(native, input).ok())
        } else {
            None
        };
        native
            .filter(|read| *read == bytes)
            .map_or_else(
                || sys::file_bytes(&fd.file, mapping.offset + address - mapping.start, input),
                Ok,
            )
            .map(|read| (read, bytes))
            .map_err(Into::into)
    }
}
