use super::*;
use crate::runtime::Fault;

impl State {
    /// 代码区满额：暂停并排空所有执行线程后整体回收，再恢复执行。与 QEMU
    /// tb_flush 相同，这是唯一需要全进程暂停的回收；撤销单个产物不暂停。
    /// 同代并发满额请求在取得 edit 锁后合并，不重复暂停或清掉新一轮已发布的产物。
    pub(super) fn flush_code(&self, expected_epoch: u64) -> io::Result<()> {
        let Some(pause) = self.control.suspend_if(
            || {
                self.code
                    .lock()
                    .expect("hosted code poisoned")
                    .arena_epoch()
                    == expected_epoch
            },
            || self.notify(),
        )?
        else {
            return Ok(());
        };
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        // 写许可已排空所有执行者；它们的 Executable 句柄随许可一同释放。
        unsafe { code.flush() }?;
        space.unwatch_all()?;
        drop(code);
        drop(space);
        pause.resume()?;
        crate::runtime::purge_thread_heap();
        self.control.request_collect();
        self.notify()
    }

    /// guest 对受监视来源页的写入：恢复该页写权限并撤下页上产物的原生准入，
    /// 返回被写的页，当前线程在原 store 处重试。这不是 guest 故障；其他线程
    /// 不暂停，仍在旧产物中的线程按 x86 交叉修改规则无需立即看到。
    pub(super) fn code_write(&self, fault: &Fault) -> io::Result<Option<u64>> {
        const DATA_ABORT: u64 = 0x24;
        const WRITE_NOT_READ: u64 = 1 << 6;
        // DFSC 0b0011xx：权限故障；首次触页的转换故障仍由 Sentry 建立映射。
        const PERMISSION: u64 = 0x0c;
        let write = fault.native_pc.is_some()
            && fault.signal() == libc::SIGSEGV
            && fault.syndrome.is_some_and(|esr| {
                esr >> 26 & 0x3f == DATA_ABORT
                    && esr & WRITE_NOT_READ != 0
                    && esr & 0x3c == PERMISSION
            });
        if !write {
            return Ok(None);
        }
        self.code_write_page(fault.address())
    }

    /// 原生 store 与 bridge 恢复都可能写入同一个受监视页。
    pub(super) fn code_write_page(&self, address: u64) -> io::Result<Option<u64>> {
        let mut space = self.space.lock().expect("hosted address space poisoned");
        if !space.unwatch_code(address)? {
            return Ok(None);
        }
        let page = address & !(AddressSpace::PAGE_SIZE - 1);
        let mut code = self.code.lock().expect("hosted code poisoned");
        code.unadmit(page..page + AddressSpace::PAGE_SIZE);
        // 正在编译该页来源的线程须按新字节重试。
        code.synchronized()?;
        Ok(Some(page))
    }

    /// A64 syscall 号：Sentry 经自己的映射把数据写入 guest 给定缓冲，不经过
    /// 执行端的写保护。x64 syscall 由 xta64 以同一 A64 号发出。
    pub(super) fn writes_user_buffers(number: u64) -> bool {
        matches!(
            number as libc::c_long,
            libc::SYS_read
                | libc::SYS_readv
                | libc::SYS_pread64
                | libc::SYS_preadv
                | libc::SYS_preadv2
                | libc::SYS_recvfrom
                | libc::SYS_recvmsg
                | libc::SYS_recvmmsg
                | libc::SYS_process_vm_readv
        )
    }

    /// 在把可能经 Sentry 写入 guest 缓冲的 syscall 交回 Sentry 前按 CID 登记。
    pub(super) fn mark_sentry_write(&self, cid: u32) {
        let index = (cid as usize) >> 6;
        let mask = 1u64 << (cid & 63);
        self.sentry_writes[index].fetch_or(mask, std::sync::atomic::Ordering::Release);
    }

    /// 认领回来的 Context 曾发出过代写 syscall 时取出并清除该位；未置位只做一次读。
    pub(super) fn take_sentry_write(&self, cid: u32) -> bool {
        let index = (cid as usize) >> 6;
        let mask = 1u64 << (cid & 63);
        let word = &self.sentry_writes[index];
        if word.load(std::sync::atomic::Ordering::Relaxed) & mask == 0 {
            return false;
        }
        word.fetch_and(!mask, std::sync::atomic::Ordering::AcqRel) & mask != 0
    }

    pub(super) fn clear_sentry_writes(&self) {
        for word in &self.sentry_writes {
            word.store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Sentry 可能写过监视页：撤下来源在这些页上的产物的准入，下次入场按实际字节
    /// 重验；折叠了这些页数据的产物按字节当场核对。A64 程序按架构规则会对写入的代码
    /// 执行 IC。
    pub(super) fn sentry_writes(&self) -> io::Result<()> {
        let space = self.space.lock().expect("hosted address space poisoned");
        let pages = space.watched_pages();
        if pages.is_empty() {
            return Ok(());
        }
        let mut code = self.code.lock().expect("hosted code poisoned");
        for page in pages {
            code.unadmit_written(&space, page..page + AddressSpace::PAGE_SIZE);
        }
        Ok(())
    }

    /// Guest 与宿主使用相同 cache 几何；页对齐平移须保留所有行/清零块边界。
    pub(super) fn cache_geometry() -> io::Result<u64> {
        let ctr: u64;
        let dczid: u64;
        unsafe {
            core::arch::asm!("mrs {ctr}, ctr_el0", "mrs {dczid}, dczid_el0",
                ctr = out(reg) ctr, dczid = out(reg) dczid,
                options(nostack, nomem, preserves_flags));
        }
        let instruction = 4 << (ctr & 15);
        let data = 4 << ((ctr >> 16) & 15);
        let zero = 4 << (dczid & 15);
        if instruction > AddressSpace::PAGE_SIZE
            || data > AddressSpace::PAGE_SIZE
            || zero > AddressSpace::PAGE_SIZE
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native cache geometry exceeds the guest page alignment",
            ));
        }
        Ok(instruction)
    }

    /// 一批已由 DSB 完成的 A64 IC IVAU：撤销字节确已改变的产物，不暂停其他
    /// 执行线程。它们若仍在旧产物中，按 A64 语义须自行 ISB 才保证看到新指令；
    /// 下一个产物出口回到分派器时会错过已撤下的索引。
    pub(super) fn invalidate_lines(&self, lines: &[u64]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let line = self.instruction_line;
        let mut ranges = lines
            .iter()
            .map(|&address| {
                let start = address & !(line - 1);
                start
                    .checked_add(line)
                    .map(|end| start..end)
                    .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))
            })
            .collect::<io::Result<Vec<_>>>()?;
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<std::ops::Range<u64>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => merged.push(range),
            }
        }
        // 执行许可使映射在核对期间稳定；不需要写许可。
        let Some(_permit) = self.control.enter()? else {
            return Ok(());
        };
        let space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        code.synchronized()?;
        for range in merged {
            for alias in space.code_aliases(range)? {
                code.retire_changed(&space, alias);
            }
        }
        Ok(())
    }
}
