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
        // SAFETY: 写许可已排空所有执行者；它们的 Executable 句柄随许可一同释放。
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
        const CACHE_MAINTENANCE: u64 = 1 << 8;
        const WRITE_NOT_READ: u64 = 1 << 6;
        // DFSC 0b0011xx：权限故障；首次触页的转换故障仍由 Sentry 建立映射。
        // 排除 ESR.CM=1（DC CIVAC 等缓存维护指令），避免误解除代码或折叠数据写监视。
        const PERMISSION: u64 = 0x0c;
        let write = fault.native_pc.is_some()
            && fault.signal() == libc::SIGSEGV
            && fault.syndrome.is_some_and(|esr| {
                esr >> 26 & 0x3f == DATA_ABORT
                    && esr & CACHE_MAINTENANCE == 0
                    && esr & WRITE_NOT_READ != 0
                    && esr & 0x3c == PERMISSION
            });
        if !write {
            return Ok(None);
        }
        self.code_write_page(fault.address())
    }

    /// 识别 `DC CIVAC` 等写权限缓存维护指令在受监视页上触发的权限故障（`ESR.CM = 1, WnR = 1`）。
    pub(super) fn is_cache_maintenance_write(fault: &Fault) -> bool {
        const DATA_ABORT: u64 = 0x24;
        const CACHE_MAINTENANCE: u64 = 1 << 8;
        const WRITE_NOT_READ: u64 = 1 << 6;
        const PERMISSION: u64 = 0x0c;
        fault.native_pc.is_some()
            && fault.signal() == libc::SIGSEGV
            && fault.syndrome.is_some_and(|esr| {
                esr >> 26 & 0x3f == DATA_ABORT
                    && esr & CACHE_MAINTENANCE != 0
                    && esr & WRITE_NOT_READ != 0
                    && esr & 0x3c == PERMISSION
            })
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

    /// 解析可能经 Sentry 写入 guest 缓冲的 A64 syscall 目标区间：`None` 表示不写用户缓冲，
    /// `Some(0..u64::MAX)` 表示多缓冲全扫，其余为精确字节区间 `start..end`（非空）。
    pub(super) fn sentry_write_range(number: u64, args: [u64; 6]) -> Option<std::ops::Range<u64>> {
        let exact = |base: u64, len: u64| {
            let end = base.saturating_add(len);
            (len != 0 && base < end).then_some(base..end)
        };
        match number as libc::c_long {
            libc::SYS_read | libc::SYS_pread64 | libc::SYS_getdents64 => exact(args[1], args[2]),
            libc::SYS_getrandom => exact(args[0], args[1]),
            libc::SYS_recvfrom => {
                if args[4] == 0 {
                    exact(args[1], args[2])
                } else {
                    Some(0..u64::MAX)
                }
            }
            libc::SYS_readv
            | libc::SYS_preadv
            | libc::SYS_preadv2
            | libc::SYS_recvmsg
            | libc::SYS_recvmmsg
            | libc::SYS_process_vm_readv => Some(0..u64::MAX),
            _ => None,
        }
    }

    /// 在把可能经 Sentry 写入 guest 缓冲的 syscall 交回 Sentry 前按 CID 登记区间。
    pub(super) fn mark_sentry_write(&self, cid: u32, number: u64, args: [u64; 6]) {
        let Some(range) = Self::sentry_write_range(number, args) else {
            return;
        };
        let slot = &self.sentry_writes[cid as usize];
        slot[0].store(range.start, std::sync::atomic::Ordering::Relaxed);
        slot[1].store(range.end, std::sync::atomic::Ordering::Release);
    }

    /// 认领回来的 Context 曾发出过代写 syscall 时取出并清除区间；未登记只做一次读。
    pub(super) fn take_sentry_write(&self, cid: u32) -> Option<std::ops::Range<u64>> {
        let slot = &self.sentry_writes[cid as usize];
        let end = slot[1].load(std::sync::atomic::Ordering::Acquire);
        if end == 0 {
            return None;
        }
        let start = slot[0].load(std::sync::atomic::Ordering::Relaxed);
        slot[1].store(0, std::sync::atomic::Ordering::Relaxed);
        Some(start..end)
    }

    pub(super) fn clear_sentry_writes(&self) {
        for slot in self.sentry_writes.iter() {
            slot[1].store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Sentry 可能写过监视页：先按精确目标区间过滤，仅当目标缓冲与监视页确有交集时
    /// 才锁 `Code` 并撤下相交页上的产物准入；常规栈/堆缓冲 `read` 零误扫。
    pub(super) fn sentry_writes(&self, range: std::ops::Range<u64>) {
        if self
            .watched_count
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            return;
        }
        let space = self.space.lock().expect("hosted address space poisoned");
        let pages = if range == (0..u64::MAX) {
            space.watched_pages()
        } else {
            space.watched_pages_in(range)
        };
        if pages.is_empty() {
            return;
        }
        let mut code = self.code.lock().expect("hosted code poisoned");
        for page in pages {
            code.unadmit_written(&space, page..page + AddressSpace::PAGE_SIZE);
        }
    }

    /// Guest 与宿主使用相同 cache 几何；页对齐平移须保留所有行/清零块边界。
    pub(super) fn cache_geometry() -> io::Result<u64> {
        let ctr: u64;
        let dczid: u64;
        // SAFETY: CTR_EL0 与 DCZID_EL0 是 EL0 可读的系统寄存器，无内存或标志副作用。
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
