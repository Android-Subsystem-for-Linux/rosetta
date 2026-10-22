use super::*;

impl AddressSpace {
    /// IC 可能使用 RW alias 的 VA，而产物依赖同一文件偏移的 RX 投影。
    /// Private view 也只是候选：其 COW 字节须独立核对，不共用内容版本。
    pub(in crate::runtime) fn code_aliases(
        &self,
        range: Range<u64>,
    ) -> io::Result<Vec<Range<u64>>> {
        let mut ranges = vec![range.clone()];
        let Some(origin) = self.mapping(range.start)? else {
            return Ok(ranges);
        };
        let Some(resource) = origin.resource else {
            return Ok(ranges);
        };
        let start = origin.offset + range.start - origin.range.start;
        let end = start + range.end.min(origin.range.end) - range.start;
        for mapping in self.mappings()? {
            if mapping.protection & libc::PROT_EXEC == 0
                || mapping
                    .resource
                    .is_none_or(|candidate| candidate.identity() != resource.identity())
            {
                continue;
            }
            let lo = start.max(mapping.offset);
            let hi = end.min(mapping.offset + mapping.range.end - mapping.range.start);
            if lo < hi {
                let alias = (mapping.range.start + lo - mapping.offset)
                    ..(mapping.range.start + hi - mapping.offset);
                if alias != range {
                    ranges.push(alias);
                }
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

    /// 冷 cache 维护允许合法 RW 阶段核对字节，不能把暂时无 EXEC 当作变化。
    pub(in crate::runtime) fn read_source_bytes(
        &self,
        start: u64,
        maximum: usize,
    ) -> io::Result<Vec<u8>> {
        self.read_source(start, maximum, libc::PROT_READ)
    }

    fn read_source(&self, start: u64, maximum: usize, required: i32) -> io::Result<Vec<u8>> {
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
        let mut bytes = Vec::<u8>::with_capacity(length);
        let local = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: length,
        };
        let remote = libc::iovec {
            iov_base: (guest.base() + start) as *mut libc::c_void,
            iov_len: length,
        };
        // 唯一远端是当前进程；内核读取实际页，包括 Private COW 和 EOF 尾页，
        // 并把读取故障作为 errno/短读返回，不在 Rust 中解引用可能故障的源码。
        let copied = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
        if copied < 0 {
            return Err(io::Error::last_os_error());
        }
        // 内核只初始化返回的 copied 字节，且不会超过本地 iov_len。
        unsafe { bytes.set_len(copied as usize) };
        Ok(bytes)
    }
}
