use super::*;

impl AddressSpace {
    /// 从当前 guest 投影读取一次有界源码快照，不读取 backing FD 或建立别名。
    ///
    /// 起点须有 guest EXEC 权限；后续缺口和权限边界终止有效前缀。宿主没有
    /// READ 权限的合法 X-only 起点返回 Unsupported，不能当成 guest 无执行权限。
    /// 原生短读保留已经复制的字节，首字节失败保留 errno，不推断 SIGBUS/SIGSEGV。
    /// 返回值不证明与并发写入的一致性；产物发布仍须由调用方管理源码生命周期。
    pub fn read_code(&self, start: u64, maximum: usize) -> io::Result<Vec<u8>> {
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
        if first.protection & libc::PROT_EXEC == 0 {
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
            if entry.protection & (libc::PROT_READ | libc::PROT_EXEC)
                != libc::PROT_READ | libc::PROT_EXEC
            {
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
