//! 16 KiB 子页模式源码分块遍历（驻留别名合并 + 未驻留后备 `pread` 回退）与底层范围读取原语。
use super::*;

pub(super) enum SourceChunk<'a> {
    Host {
        address: u64,
        len: usize,
    },
    Backing {
        resource: &'a Arc<FileResource>,
        offset: u64,
        len: usize,
    },
}

impl AddressSpace {
    /// 16 KiB 子页模式下的按 4 KiB 块遍历：驻留页合并连续宿主 VA，被淘汰的共享后备槽回退 `pread`。
    pub(super) fn for_each_source_chunk<'a>(
        &'a self,
        start: u64,
        length: usize,
        required: i32,
        mut visit: impl FnMut(SourceChunk<'a>) -> io::Result<bool>,
    ) -> io::Result<()> {
        let (guest, ledger) = self.live_parts()?;
        let base = guest.base();
        let subpage = self.subpage.as_ref().expect("subpage mode");
        let end = start + length as u64;
        let mut cur = start;
        let mut pending_host: Option<(u64, usize)> = None;
        let mut cached_eof: Option<(u64, u64)> = None;
        while cur < end {
            let next_page = (cur & !(Self::PAGE_SIZE - 1)) + Self::PAGE_SIZE;
            let step = (end.min(next_page) - cur) as usize;
            let vpn = (cur >> 12) as usize;
            let pte = subpage.table.load(vpn);
            if pte == 0 || (pte & PTE_ALIAS_RESIDENT != 0) {
                // 在真实 16 KiB 宿主内核上，小于 16 KiB 的文件尾会零填满整张 16 KiB folio，
                // 须按 4 KiB 逻辑文件尾截断/报错以保持 Linux 4 KiB 取码与 SIGBUS 语义。
                if let Some((lo, entry)) = ledger.get(cur)
                    && let Some(resource) = entry.resource.as_ref()
                {
                    let eof_4k = match cached_eof {
                        Some((id, eof)) if id == resource.id() => eof,
                        _ => {
                            let eof = rustix::fs::fstat(resource.file()).map_or(u64::MAX, |stat| {
                                if (stat.st_mode & libc::S_IFMT) == libc::S_IFREG {
                                    u64::try_from(stat.st_size)
                                        .unwrap_or(0)
                                        .next_multiple_of(Self::PAGE_SIZE)
                                } else {
                                    u64::MAX
                                }
                            });
                            cached_eof = Some((resource.id(), eof));
                            eof
                        }
                    };
                    if entry.offset + (cur - lo) >= eof_4k {
                        if let Some((addr, len)) = pending_host.take() {
                            let _ = visit(SourceChunk::Host { address: addr, len })?;
                            return Ok(());
                        }
                        if cur == start {
                            return Err(io::Error::from_raw_os_error(libc::EFAULT));
                        }
                        return Ok(());
                    }
                }
                let host_va = if pte == 0 {
                    base + cur
                } else {
                    SubpageTable::translate_host(base, cur, pte)
                };
                match pending_host {
                    Some((addr, len)) if addr + len as u64 == host_va => {
                        pending_host = Some((addr, len + step));
                    }
                    Some((addr, len)) => {
                        if !visit(SourceChunk::Host { address: addr, len })? {
                            return Ok(());
                        }
                        pending_host = Some((host_va, step));
                    }
                    None => pending_host = Some((host_va, step)),
                }
            } else {
                if let Some((addr, len)) = pending_host.take()
                    && !visit(SourceChunk::Host { address: addr, len })?
                {
                    return Ok(());
                }
                let Some((lo, entry)) = ledger.get(cur) else {
                    break;
                };
                if entry.protection & required != required {
                    break;
                }
                let Some(resource) = entry.resource.as_ref() else {
                    return Err(io::Error::from_raw_os_error(libc::EFAULT));
                };
                if !visit(SourceChunk::Backing {
                    resource,
                    offset: entry.offset + (cur - lo),
                    len: step,
                })? {
                    return Ok(());
                }
            }
            cur += step as u64;
        }
        if let Some((addr, len)) = pending_host {
            let _ = visit(SourceChunk::Host { address: addr, len })?;
        }
        Ok(())
    }

    /// 对未驻留共享文件槽执行 `pread` 回退：遵循 Linux 4 KiB 文件尾零填充，越过常规文件尾页返回 `EFAULT`。
    pub(super) fn pread_page_tail(
        resource: &FileResource,
        file_off: u64,
        dst: &mut [u8],
    ) -> io::Result<usize> {
        let stat = rustix::fs::fstat(resource.file())?;
        let is_regular = (stat.st_mode & libc::S_IFMT) == libc::S_IFREG;
        let file_size = u64::try_from(stat.st_size).unwrap_or(0);
        if is_regular {
            let eof_4k = file_size.next_multiple_of(Self::PAGE_SIZE);
            if file_off >= eof_4k {
                return Err(io::Error::from_raw_os_error(libc::EFAULT));
            }
        }
        let mut total = 0usize;
        while total < dst.len() && (!is_regular || file_off + (total as u64) < file_size) {
            let n = rustix::io::pread(resource.file(), &mut dst[total..], file_off + total as u64)?;
            if n == 0 {
                break;
            }
            total += n;
        }
        if total < dst.len() {
            dst[total..].fill(0);
        }
        Ok(dst.len())
    }

    /// 分配恰好 `length` 字节缓冲并读入 `address..address + length`。
    ///
    /// # Safety
    /// `address..address + length` 必须来自 `source_range` 且在调用期间位于活 guest 窗口内。
    pub(super) unsafe fn read_range_vec(
        &self,
        address: u64,
        length: usize,
        try_fixup: bool,
    ) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::<u8>::with_capacity(length);
        // SAFETY: 遵循本方法的调用方前提。
        let copied = unsafe {
            self.read_range_uninit(
                address,
                &mut bytes.spare_capacity_mut()[..length],
                try_fixup,
            )?
        };
        // SAFETY: `read_range_uninit` 保证返回的 `copied <= length` 字节均已初始化。
        unsafe { bytes.set_len(copied) };
        Ok(bytes)
    }

    /// 将活 guest 窗口内 `address..address + dst.len()` 读取到 `dst`，返回实际写入的字节数。
    ///
    /// # Safety
    /// `address..address + dst.len()` 必须来自 `source_range` 且在调用期间位于活 guest 窗口内。
    pub(super) unsafe fn read_range_uninit(
        &self,
        address: u64,
        dst: &mut [std::mem::MaybeUninit<u8>],
        try_fixup: bool,
    ) -> io::Result<usize> {
        if try_fixup && crate::runtime::signal::Registration::has_source_fixup() {
            // SAFETY: has_source_fixup 已验证活跃信号处置与同步 SIGSEGV/SIGBUS 放行，
            // 调用方已保证 `address..address + dst.len()` 位于活 guest 窗口内，
            // `source_copy_uninit` 仅写入 `dst` 并在信号故障时精确返回 Err。
            if unsafe { crate::runtime::asm::source_copy_uninit(dst, address) }.is_ok() {
                return Ok(dst.len());
            }
        }
        let local = libc::iovec {
            iov_base: dst.as_mut_ptr().cast(),
            iov_len: dst.len(),
        };
        let remote = libc::iovec {
            iov_base: address as *mut libc::c_void,
            iov_len: dst.len(),
        };
        // 唯一远端是当前进程；内核读取实际页，包括 Private COW 和 EOF 尾页，
        // 并把读取故障作为 errno/短读返回，不在 Rust 中解引用可能故障的源码。
        // SAFETY: `local` 指向 `dst` 的有效可写缓冲，`self.pid` 为当前进程。
        let copied = unsafe { libc::process_vm_readv(self.pid, &local, 1, &remote, 1, 0) };
        if copied < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(copied as usize)
    }
}
