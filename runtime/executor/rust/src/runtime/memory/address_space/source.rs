mod chunk;

use super::*;
use crate::soft_mmu::PTE_ALIAS_RESIDENT;
use chunk::SourceChunk;

impl AddressSpace {
    pub(in crate::runtime) fn is_execution_mapping(&self, pc: u64) -> io::Result<bool> {
        Ok(self.mapping(pc)?.is_some_and(|mapping| {
            mapping
                .resource
                .is_some_and(|resource| resource.execution().is_some())
        }))
    }

    /// 计算原生代码位图覆盖的有效排他 VA 上界：未启用位图时为 0，配置为 0 时取窗口容量，否则钳位至窗口容量。
    pub(in crate::runtime) fn effective_native_code_va_limit(
        config: &asl_abi_shim::ExecutionConfig,
        capacity: u64,
    ) -> u64 {
        if config.native_code_bitmap == 0 {
            0
        } else if config.native_code_va_limit != 0 {
            config.native_code_va_limit.min(capacity)
        } else {
            capacity
        }
    }

    /// 返回 `pc` 在 `native_code_bitmap` 中对应的客体字节地址；位图未启用或越界时返回 `Ok(None)`。
    pub(in crate::runtime) fn native_code_bitmap_byte(&self, pc: u64) -> io::Result<Option<u64>> {
        let Some(config) = self
            .execution
            .as_deref()
            .filter(|config| config.native_code_bitmap != 0)
        else {
            return Ok(None);
        };
        let capacity = self.capacity()?;
        let va_limit = Self::effective_native_code_va_limit(config, capacity);
        if pc >= va_limit {
            return Ok(None);
        }
        Ok(config
            .native_code_bitmap
            .checked_add(pc >> 15)
            .filter(|&addr| addr < capacity))
    }

    /// 按 `ExecutionConfig.native_code_bitmap` 与 `native_code_va_limit` 判断 `pc` 所在 4 KiB 页是否标记为原生 A64 代码页。
    /// 位图未配置、`pc` 超出有效 VA 上界或稀疏位图页未映射/不可读时均按 `false` 处理。
    pub(in crate::runtime) fn is_native_code(&self, pc: u64) -> io::Result<bool> {
        let Some(byte_addr) = self.native_code_bitmap_byte(pc)? else {
            return Ok(false);
        };
        let mut byte = [0u8; 1];
        let Ok(1) = self.read_source_into(byte_addr, &mut byte, libc::PROT_READ, true) else {
            return Ok(false);
        };
        Ok(((byte[0] >> ((pc >> 12) & 7)) & 1) != 0)
    }

    /// 检查 `[start, start + len)` 覆盖的任意 4 KiB 页是否在 `native_code_bitmap` 置位。
    pub(in crate::runtime) fn range_has_native_code(
        &self,
        start: u64,
        len: u64,
    ) -> io::Result<bool> {
        if len == 0
            || self
                .execution
                .as_deref()
                .is_none_or(|config| config.native_code_bitmap == 0)
        {
            return Ok(false);
        }
        let end = start.saturating_add(len);
        let mut page = start & !(Self::PAGE_SIZE - 1);
        while page < end {
            if self.is_native_code(page)? {
                return Ok(true);
            }
            let Some(next) = page.checked_add(Self::PAGE_SIZE) else {
                break;
            };
            page = next;
        }
        Ok(false)
    }

    /// pc 处的执行映像入口；映像的其余偏移与普通映射都不是入口。
    pub(in crate::runtime) fn execution_entry(
        &self,
        pc: u64,
        isa: crate::source::Isa,
    ) -> io::Result<Option<crate::execution::ExecutionBinding>> {
        let Some(mapping) = self.mapping(pc)? else {
            return Ok(None);
        };
        let Some(image) = mapping.resource.and_then(|resource| resource.execution()) else {
            return Ok(None);
        };
        let offset = mapping.offset + (pc - mapping.range.start);
        Ok(
            crate::execution::ExecutionBinding::at(pc - offset, offset, &image.config)
                .filter(|binding| binding.entry.isa() == isa),
        )
    }

    /// 映射编辑是否可能改变已准入产物依赖的 guest 代码或折叠的数据：范围内已有
    /// guest EXEC 或监视页，或越出 guest 投影。产物来源须带 guest EXEC，宿主页从不带
    /// EXEC；折叠数据的页不受监视时，读取它的产物已撤下准入。其余编辑只改数据页或
    /// 新授予 EXEC，由内核对并发访存原子生效。无法判断时按代码处理。
    pub(in crate::runtime) fn edit_affects_code(&self, start: u64, length: u64) -> bool {
        let Some(end) = start.checked_add(length) else {
            return true;
        };
        let Ok((guest, ledger)) = self.live_parts() else {
            return true;
        };
        end > guest.capacity() as u64
            || ledger.executable_overlaps(start..end)
            || self.watches(start..end)
            || self.has_folded_readonly(start..end)
    }

    /// IC 可能使用 RW alias 的 VA，且合并区间可跨越空洞或多个文件映射，而产物依赖同一
    /// 文件偏移的 RX 投影。Private view 也只是候选：其 COW 字节须独立核对，不共用内容版本。
    pub(in crate::runtime) fn code_aliases(
        &self,
        range: Range<u64>,
    ) -> io::Result<Vec<Range<u64>>> {
        let (_, ledger) = self.live_parts()?;
        let mut aliases = Vec::new();
        for (origin_start, origin) in ledger.overlapping(range.clone()) {
            let Some(resource) = origin.resource.as_ref() else {
                continue;
            };
            let sub_start = range.start.max(origin_start);
            let sub_end = range.end.min(origin.end);
            let file_start = origin.offset + (sub_start - origin_start);
            let file_end = file_start + (sub_end - sub_start);
            for (cand_start, candidate) in ledger.iter() {
                if candidate.protection & libc::PROT_EXEC == 0
                    || candidate
                        .resource
                        .as_ref()
                        .is_none_or(|c| c.identity() != resource.identity())
                {
                    continue;
                }
                let lo = file_start.max(candidate.offset);
                let hi = file_end.min(candidate.offset + (candidate.end - cand_start));
                if lo < hi {
                    let alias = (cand_start + (lo - candidate.offset))
                        ..(cand_start + (hi - candidate.offset));
                    if alias.start < range.start || alias.end > range.end {
                        aliases.push(alias);
                    }
                }
            }
        }
        aliases.sort_by_key(|alias| (alias.start, alias.end));
        let mut ranges = Vec::with_capacity(1 + aliases.len());
        ranges.push(range);
        for alias in aliases {
            match ranges[1..].last_mut() {
                Some(last) if alias.start <= last.end => last.end = last.end.max(alias.end),
                _ => ranges.push(alias),
            }
        }
        Ok(ranges)
    }

    /// 从当前 guest 投影读取一次有界源码快照，不建立新别名。
    ///
    /// 起点须有 guest EXEC 权限；后续缺口和权限边界终止有效前缀。宿主没有
    /// READ 权限的合法 X-only 起点返回 Unsupported，不能当成 guest 无执行权限。
    /// 原生短读保留已经复制的字节，首字节失败保留 errno，不推断 SIGBUS/SIGSEGV。
    /// 返回值不证明与并发写入的一致性；产物发布仍须由调用方管理源码生命周期。
    pub fn read_code(&self, start: u64, maximum: usize) -> io::Result<Vec<u8>> {
        self.read_source(start, maximum, libc::PROT_READ | libc::PROT_EXEC)
    }

    /// 零分配读取可执行 guest 代码前缀到栈缓冲，返回实际写入的字节数。
    pub(in crate::runtime) fn read_code_into(
        &self,
        start: u64,
        dst: &mut [u8],
    ) -> io::Result<usize> {
        self.read_source_into(start, dst, libc::PROT_READ | libc::PROT_EXEC, true)
    }

    /// 冷 cache 维护允许合法 RW 阶段核对字节，不能把暂时无 EXEC 当作变化。
    pub(in crate::runtime) fn read_source_bytes(
        &self,
        start: u64,
        maximum: usize,
    ) -> io::Result<Vec<u8>> {
        self.read_source(start, maximum, libc::PROT_READ)
    }

    /// 无分配的热入场核对；不把可能故障的 guest 内存构造成 Rust 引用。
    ///
    /// # Safety
    /// 调用线程已安装 runtime 信号处置并放行同步 SIGSEGV/SIGBUS，且整个
    /// 调用期间持有映射的执行许可/编辑排他权。源码本身可以被外部写入或
    /// 截断：精确 source-load PC 将读取故障正常返回，随后沿冷路径重建。
    pub(in crate::runtime) unsafe fn matches_code(&self, start: u64, expected: &[u8]) -> bool {
        // SAFETY: 沿用 `matches_code` 前提。
        unsafe { self.matches_range(start, expected, libc::PROT_READ | libc::PROT_EXEC) }
    }

    /// 与 matches_code 相同，用于折叠的 guest 数据：只要求可读。
    ///
    /// # Safety
    /// 与 matches_code 相同。
    pub(in crate::runtime) unsafe fn matches_data(&self, start: u64, expected: &[u8]) -> bool {
        // SAFETY: 沿用 `matches_data` 前提。
        unsafe { self.matches_range(start, expected, libc::PROT_READ) }
    }

    unsafe fn matches_range(&self, start: u64, expected: &[u8], required: i32) -> bool {
        if self.subpage.is_none() {
            let Ok((address, length)) = self.source_range(start, expected.len(), required) else {
                return false;
            };
            return length == expected.len()
                // SAFETY: `address..address + length` 在活 guest 窗口内，调用方已放行同步信号。
                && unsafe { crate::runtime::asm::source_matches(address, expected) };
        }
        let Ok(length) = self.source_length(start, expected.len(), required) else {
            return false;
        };
        if length != expected.len() {
            return false;
        }
        let mut matched = true;
        let mut offset = 0usize;
        let ok = self.for_each_source_chunk(start, length, required, |chunk| {
            let len = match chunk {
                SourceChunk::Host { address, len } => {
                    // SAFETY: 沿用 `matches_range` 前提，`address..address + len` 位于驻留宿主页。
                    if !unsafe {
                        crate::runtime::asm::source_matches(
                            address,
                            &expected[offset..offset + len],
                        )
                    } {
                        matched = false;
                        return Ok(false);
                    }
                    len
                }
                SourceChunk::Backing {
                    resource,
                    offset: file_off,
                    len,
                } => {
                    let mut buf = [0u8; Self::PAGE_SIZE as usize];
                    let slice = &mut buf[..len];
                    let Ok(n) = Self::pread_page_tail(resource, file_off, slice) else {
                        matched = false;
                        return Ok(false);
                    };
                    if n != len || slice != &expected[offset..offset + len] {
                        matched = false;
                        return Ok(false);
                    }
                    len
                }
            };
            offset += len;
            Ok(true)
        });
        ok.is_ok() && matched && offset == expected.len()
    }

    /// 与 matches_code 相同的信号/同步前提；完整读取四字节后才算可取。
    ///
    /// # Safety
    /// 已安装信号处置、放行同步 SIGSEGV/SIGBUS，并保持映射的执行或编辑权。
    pub(in crate::runtime) unsafe fn code_readable(&self, pc: u64) -> bool {
        if self.subpage.is_none() {
            let Ok((address, 4)) = self.source_range(pc, 4, libc::PROT_READ | libc::PROT_EXEC)
            else {
                return false;
            };
            // SAFETY: 沿用 `code_readable` 前提，`address..address + 4` 在活 guest 窗口内。
            return unsafe { crate::runtime::asm::source_readable(address) };
        }
        let Ok(4) = self.source_length(pc, 4, libc::PROT_READ | libc::PROT_EXEC) else {
            return false;
        };
        let mut ok_all = true;
        let mut checked = 0usize;
        let res = self.for_each_source_chunk(pc, 4, libc::PROT_READ | libc::PROT_EXEC, |chunk| {
            match chunk {
                SourceChunk::Host { address, len } => {
                    let readable = if len == 4 {
                        // SAFETY: 沿用 `code_readable` 前提。
                        unsafe { crate::runtime::asm::source_readable(address) }
                    } else {
                        let mut tmp = [0u8; 4];
                        // SAFETY: 沿用 `code_readable` 前提。
                        unsafe { crate::runtime::asm::source_copy(&mut tmp[..len], address) }
                            .is_ok()
                    };
                    if !readable {
                        ok_all = false;
                        return Ok(false);
                    }
                    checked += len;
                }
                SourceChunk::Backing {
                    resource,
                    offset: file_off,
                    len,
                } => {
                    let mut tmp = [0u8; 4];
                    if Self::pread_page_tail(resource, file_off, &mut tmp[..len])
                        .ok()
                        .is_none_or(|n| n != len)
                    {
                        ok_all = false;
                        return Ok(false);
                    }
                    checked += len;
                }
            }
            Ok(true)
        });
        res.is_ok() && ok_all && checked == 4
    }

    /// 比对 guest 源码字节是否与 `expected` 完全一致（只要求可读）。
    /// 当前线程信号 fixup 可用且放行同步故障信号时走零分配 `asm::source_matches`，否则回退内核读取。
    #[cfg(test)]
    pub(in crate::runtime) fn source_bytes_match(&self, start: u64, expected: &[u8]) -> bool {
        self.source_bytes_match_with(
            start,
            expected,
            crate::runtime::signal::Registration::source_fixup(),
        )
    }

    /// 比对 guest 源码字节是否与 `expected` 完全一致（只要求可读），
    /// 复用循环外已判定的信号 fixup 状态。
    pub(in crate::runtime) fn source_bytes_match_with(
        &self,
        start: u64,
        expected: &[u8],
        fixup: crate::runtime::signal::SourceFixup,
    ) -> bool {
        if fixup.available() {
            // SAFETY: SourceFixup 由 Registration::source_fixup 在当前线程判定，
            // 已验证活跃信号处置与同步 SIGSEGV/SIGBUS 放行，
            // 映射在调用期间由调用方持有的 AS 锁或执行许可保持有效。
            unsafe { self.matches_data(start, expected) }
        } else {
            self.read_source_with_fixup(start, expected.len(), libc::PROT_READ, false)
                .is_ok_and(|bytes| bytes.as_slice() == expected)
        }
    }

    /// 检查 `pc` 处四字节指令是否完整可读（要求可读且有 guest EXEC）。
    /// 当前线程信号 fixup 可用且放行同步故障信号时走零分配 `asm::source_readable`，否则回退内核读取。
    #[cfg(test)]
    pub(in crate::runtime) fn is_code_readable(&self, pc: u64) -> bool {
        self.is_code_readable_with(pc, crate::runtime::signal::Registration::source_fixup())
    }

    /// 检查 `pc` 处四字节指令是否完整可读（要求可读且有 guest EXEC），
    /// 复用循环外已判定的信号 fixup 状态。
    pub(in crate::runtime) fn is_code_readable_with(
        &self,
        pc: u64,
        fixup: crate::runtime::signal::SourceFixup,
    ) -> bool {
        if fixup.available() {
            // SAFETY: SourceFixup 由 Registration::source_fixup 在当前线程判定，
            // 已验证活跃信号处置与同步 SIGSEGV/SIGBUS 放行，
            // 映射在调用期间由调用方持有的 AS 锁或执行许可保持有效。
            unsafe { self.code_readable(pc) }
        } else {
            let mut bytes = [0u8; 4];
            self.read_source_into(pc, &mut bytes, libc::PROT_READ | libc::PROT_EXEC, false)
                .is_ok_and(|copied| copied == 4)
        }
    }

    fn source_length(&self, start: u64, maximum: usize, required: i32) -> io::Result<usize> {
        let (guest, ledger) = self.live_parts()?;
        if maximum == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let requested_end = start
            .checked_add(maximum as u64)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        if start >= guest.capacity() as u64 {
            return Err(io::Error::from_raw_os_error(libc::EFAULT));
        }
        let (_, first) = ledger
            .get(start)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EFAULT))?;
        if required & libc::PROT_EXEC != 0 && first.protection & libc::PROT_EXEC == 0 {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        if first.protection & libc::PROT_READ == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "execute-only guest mapping has no readable host projection",
            ));
        }
        let limit = requested_end.min(guest.capacity() as u64);
        let mut end = first.end.min(limit);
        while end < limit {
            let Some((_, entry)) = ledger.get(end) else {
                break;
            };
            if entry.protection & required != required {
                break;
            }
            end = entry.end.min(limit);
        }
        Ok((end - start) as usize)
    }

    fn source_range(&self, start: u64, maximum: usize, required: i32) -> io::Result<(u64, usize)> {
        let length = self.source_length(start, maximum, required)?;
        let guest = self.guest.as_ref().expect("live guest");
        Ok((guest.base() + start, length))
    }

    fn read_source(&self, start: u64, maximum: usize, required: i32) -> io::Result<Vec<u8>> {
        self.read_source_with_fixup(start, maximum, required, true)
    }

    fn read_source_with_fixup(
        &self,
        start: u64,
        maximum: usize,
        required: i32,
        try_fixup: bool,
    ) -> io::Result<Vec<u8>> {
        if self.subpage.is_none() {
            let (address, length) = self.source_range(start, maximum, required)?;
            // SAFETY: `source_range` 保证了 `address..address + length` 位于活 guest 窗口内。
            return unsafe { self.read_range_vec(address, length, try_fixup) };
        }
        let length = self.source_length(start, maximum, required)?;
        let mut bytes = vec![0u8; length];
        let copied = self.read_source_into(start, &mut bytes, required, try_fixup)?;
        bytes.truncate(copied);
        Ok(bytes)
    }

    fn read_source_into(
        &self,
        start: u64,
        dst: &mut [u8],
        required: i32,
        try_fixup: bool,
    ) -> io::Result<usize> {
        if self.subpage.is_none() {
            let (address, length) = self.source_range(start, dst.len(), required)?;
            // SAFETY: `dst[..length]` 为已初始化可写切片，转成 `MaybeUninit<u8>` 写入完全安全。
            let uninit = unsafe {
                std::slice::from_raw_parts_mut(
                    dst.as_mut_ptr().cast::<std::mem::MaybeUninit<u8>>(),
                    length,
                )
            };
            // SAFETY: `source_range` 保证了 `address..address + length` 位于活 guest 窗口内。
            return unsafe { self.read_range_uninit(address, uninit, try_fixup) };
        }
        let length = self.source_length(start, dst.len(), required)?;
        let mut copied = 0usize;
        self.for_each_source_chunk(start, length, required, |chunk| match chunk {
            SourceChunk::Host { address, len } => {
                // SAFETY: `dst[copied..copied + len]` 为已初始化可写切片。
                let uninit = unsafe {
                    std::slice::from_raw_parts_mut(
                        dst[copied..copied + len]
                            .as_mut_ptr()
                            .cast::<std::mem::MaybeUninit<u8>>(),
                        len,
                    )
                };
                // SAFETY: `address..address + len` 位于存活宿主窗口或驻留别名槽内。
                match unsafe { self.read_range_uninit(address, uninit, try_fixup) } {
                    Ok(n) => {
                        copied += n;
                        Ok(n == len)
                    }
                    Err(error) if copied == 0 => Err(error),
                    Err(_) => Ok(false),
                }
            }
            SourceChunk::Backing {
                resource,
                offset: file_off,
                len,
            } => match Self::pread_page_tail(resource, file_off, &mut dst[copied..copied + len]) {
                Ok(n) => {
                    copied += n;
                    Ok(n == len)
                }
                Err(error) if copied == 0 => Err(error),
                Err(_) => Ok(false),
            },
        })?;
        Ok(copied)
    }
}
