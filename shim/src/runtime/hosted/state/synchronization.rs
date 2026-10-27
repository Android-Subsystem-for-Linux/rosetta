use super::*;

impl State {
    /// 代码区满额：暂停并排空所有执行线程后整体回收，再恢复执行。
    pub(super) fn flush_code(&self) -> io::Result<()> {
        let pause = self.control.suspend(|| self.notify())?;
        let mut code = self.code.lock().expect("hosted code poisoned");
        // 写许可已排空所有执行者；它们的 Executable 句柄随许可一同释放。
        unsafe { code.flush() };
        drop(code);
        pause.resume()
    }

    pub(super) fn refresh_instruction(&self, pc: u64, isa: crate::source::Isa) -> io::Result<()> {
        let pause = self.control.suspend(|| self.notify())?;
        let space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        // 同一已登记 native 线程；writer 已排空所有旧执行许可。
        unsafe { code.refresh(pc, isa, &space) };
        drop(code);
        drop(space);
        pause.resume()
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

    pub(super) fn invalidate_instruction(&self, address: u64) -> io::Result<()> {
        let start = address & !(self.instruction_line - 1);
        let end = start
            .checked_add(self.instruction_line)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let Some(permit) = self.control.enter()? else {
            return Ok(());
        };
        let changed = {
            let space = self.space.lock().expect("hosted address space poisoned");
            let mut code = self.code.lock().expect("hosted code poisoned");
            code.synchronized()?;
            space
                .code_aliases(start..end)?
                .into_iter()
                .any(|range| !code.changed(&space, range).is_empty())
        };
        drop(permit);
        if changed {
            // 只有实际变更的当前产物需要等待执行者退出。重新取字节，不能把
            // 前一次检查后已重新编译的正确产物也无条件删除。
            let pause = self.control.suspend(|| self.notify())?;
            let space = self.space.lock().expect("hosted address space poisoned");
            let mut code = self.code.lock().expect("hosted code poisoned");
            for range in space.code_aliases(start..end)? {
                code.retire_changed(&space, range);
            }
            drop(code);
            drop(space);
            pause.resume()?;
        }
        Ok(())
    }
}
