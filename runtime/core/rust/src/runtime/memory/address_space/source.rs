use super::*;

impl AddressSpace {
    pub(in crate::runtime) fn is_execution_mapping(&self, pc: u64) -> io::Result<bool> {
        Ok(self.mapping(pc)?.is_some_and(|mapping| {
            mapping
                .resource
                .is_some_and(|resource| resource.execution().is_some())
        }))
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
        self.capacity().map_or(true, |capacity| end > capacity)
            || self
                .ledger
                .as_ref()
                .expect("live ledger")
                .executable_overlaps(start..end)
            || self.watches(start..end)
            || self.has_folded_readonly(start..end)
    }

    /// IC 可能使用 RW alias 的 VA，且合并区间可跨越空洞或多个文件映射，而产物依赖同一
    /// 文件偏移的 RX 投影。Private view 也只是候选：其 COW 字节须独立核对，不共用内容版本。
    pub(in crate::runtime) fn code_aliases(
        &self,
        range: Range<u64>,
    ) -> io::Result<Vec<Range<u64>>> {
        self.live()?;
        let ledger = self.ledger.as_ref().expect("live ledger");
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

    /// 从当前 guest 投影读取一次有界源码快照，不读取 backing FD 或建立别名。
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
        let (address, length) =
            self.source_range(start, dst.len(), libc::PROT_READ | libc::PROT_EXEC)?;
        if crate::runtime::signal::Registration::has_source_fixup() {
            // SAFETY: has_source_fixup 已验证活跃信号处置与同步 SIGSEGV/SIGBUS 放行，
            // `source_range` 保证了 `address..address + length` 位于活 guest 窗口内，
            // `dst[..length]` 为已初始化可写切片，转成 `MaybeUninit<u8>` 写入完全安全。
            let uninit = unsafe {
                std::slice::from_raw_parts_mut(
                    dst.as_mut_ptr().cast::<std::mem::MaybeUninit<u8>>(),
                    length,
                )
            };
            // SAFETY: 同上；`source_copy_uninit` 仅写入 `uninit` 并在信号故障时精确返回 Err。
            if unsafe { crate::runtime::asm::source_copy_uninit(uninit, address) }.is_ok() {
                return Ok(length);
            }
        }
        let local = libc::iovec {
            iov_base: dst.as_mut_ptr().cast(),
            iov_len: length,
        };
        let remote = libc::iovec {
            iov_base: address as *mut libc::c_void,
            iov_len: length,
        };
        // SAFETY: `local` 指向 `dst` 的前 `length` 字节，`self.pid` 为当前进程。
        let copied = unsafe { libc::process_vm_readv(self.pid, &local, 1, &remote, 1, 0) };
        if copied < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(copied as usize)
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
        let Ok((address, length)) =
            self.source_range(start, expected.len(), libc::PROT_READ | libc::PROT_EXEC)
        else {
            return false;
        };
        length == expected.len()
            // SAFETY: 沿用 `matches_code` 前提，`address..address + length` 在活 guest 窗口内。
            && unsafe { crate::runtime::asm::source_matches(address, expected) }
    }

    /// 与 matches_code 相同，用于折叠的 guest 数据：只要求可读。
    ///
    /// # Safety
    /// 与 matches_code 相同。
    pub(in crate::runtime) unsafe fn matches_data(&self, start: u64, expected: &[u8]) -> bool {
        let Ok((address, length)) = self.source_range(start, expected.len(), libc::PROT_READ)
        else {
            return false;
        };
        length == expected.len()
            // SAFETY: 沿用 `matches_code` 前提，`address..address + length` 在活 guest 窗口内。
            && unsafe { crate::runtime::asm::source_matches(address, expected) }
    }

    /// 与 matches_code 相同的信号/同步前提；完整读取四字节后才算可取。
    ///
    /// # Safety
    /// 已安装信号处置、放行同步 SIGSEGV/SIGBUS，并保持映射的执行或编辑权。
    pub(in crate::runtime) unsafe fn code_readable(&self, pc: u64) -> bool {
        let Ok((address, 4)) = self.source_range(pc, 4, libc::PROT_READ | libc::PROT_EXEC) else {
            return false;
        };
        // SAFETY: 沿用 `code_readable` 前提，`address..address + 4` 在活 guest 窗口内。
        unsafe { crate::runtime::asm::source_readable(address) }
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
            self.source_range(start, expected.len(), libc::PROT_READ)
                .and_then(|(address, length)| self.read_source_kernel(address, length))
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
            self.source_range(pc, 4, libc::PROT_READ | libc::PROT_EXEC)
                .ok()
                .filter(|&(_, length)| length == 4)
                .is_some_and(|(address, _)| {
                    self.read_source_kernel(address, 4)
                        .is_ok_and(|bytes| bytes.len() == 4)
                })
        }
    }

    fn source_range(&self, start: u64, maximum: usize, required: i32) -> io::Result<(u64, usize)> {
        self.live()?;
        if maximum == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let requested_end = start
            .checked_add(maximum as u64)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let guest = self.guest.as_ref().expect("live guest");
        if start >= guest.capacity() as u64 {
            return Err(io::Error::from_raw_os_error(libc::EFAULT));
        }
        let ledger = self.ledger.as_ref().expect("live ledger");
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
        let length = (end - start) as usize;
        Ok((guest.base() + start, length))
    }

    fn read_source(&self, start: u64, maximum: usize, required: i32) -> io::Result<Vec<u8>> {
        let (address, length) = self.source_range(start, maximum, required)?;
        if crate::runtime::signal::Registration::has_source_fixup() {
            let mut bytes = Vec::<u8>::with_capacity(length);
            // SAFETY: has_source_fixup 已验证活跃信号处置与同步 SIGSEGV/SIGBUS 放行，
            // `source_range` 保证了 `address..address + length` 位于活 guest 窗口内。
            if unsafe {
                crate::runtime::asm::source_copy_uninit(
                    &mut bytes.spare_capacity_mut()[..length],
                    address,
                )
            }
            .is_ok()
            {
                // SAFETY: `source_copy_uninit` 返回 `Ok(())` 表示前 `length` 字节均已写入。
                unsafe { bytes.set_len(length) };
                return Ok(bytes);
            }
        }
        self.read_source_kernel(address, length)
    }

    fn read_source_kernel(&self, address: u64, length: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::<u8>::with_capacity(length);
        let local = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: length,
        };
        let remote = libc::iovec {
            iov_base: address as *mut libc::c_void,
            iov_len: length,
        };
        // 唯一远端是当前进程；内核读取实际页，包括 Private COW 和 EOF 尾页，
        // 并把读取故障作为 errno/短读返回，不在 Rust 中解引用可能故障的源码。
        // SAFETY: `local` 指向容量至少为 `length` 的有效缓冲，`self.pid` 为当前进程。
        let copied = unsafe { libc::process_vm_readv(self.pid, &local, 1, &remote, 1, 0) };
        if copied < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 内核只初始化返回的 `copied` 字节，且不会超过本地 `iov_len`。
        unsafe { bytes.set_len(copied as usize) };
        Ok(bytes)
    }
}
