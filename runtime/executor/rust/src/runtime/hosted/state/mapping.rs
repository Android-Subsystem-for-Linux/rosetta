use super::*;
use crate::runtime::memory::MappingError;
use std::ops::Range;

impl State {
    pub(in super::super) fn dispatch(&self, number: u64, args: [u64; 6]) -> io::Result<i64> {
        let number = number as libc::c_long;
        if number == libc::SYS_membarrier {
            return Ok(Self::membarrier(args));
        }
        if !matches!(
            number,
            libc::SYS_mmap | libc::SYS_mprotect | libc::SYS_munmap
        ) {
            return Ok(-i64::from(libc::ENOSYS));
        }
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let range = args[0]..args[0].saturating_add(args[1]);
        let grants_exec = number != libc::SYS_munmap && args[2] & libc::PROT_EXEC as u64 != 0;
        // 上游 Release 归还空闲 executor 前会 unmap 整段 guest 窗口；借此主动清空 L1 代码区
        // 并把物理页和 mimalloc 堆归还内核，保留已预热的进程与共享 L2 持久缓存。
        let full_guest_unmap =
            number == libc::SYS_munmap && args[0] == 0 && args[1] >= space.capacity()?;
        let enabling_x64 = self.enabling_x64(&space, number, args);
        if enabling_x64 {
            crate::runtime::atomic_sync::enable();
        }
        // 替换、解除或改变已有 guest 代码的编辑，以及 16 KiB 宿主上可能降级同宿主页旁观子页或
        // 回收/淘汰 AliasPool 槽的编辑，须在执行者排空后生效。首次映射执行映像前同样须暂停并排空
        // 跳过 atomic_sync 入场的纯 A64 线程，再发布映射。暂停须先于 AS 锁。
        let pause =
            if full_guest_unmap || enabling_x64 || space.edit_requires_pre_suspend(number, args) {
                drop(space);
                let pause = self.control.suspend(|| self.notify())?;
                space = self.space.lock().expect("hosted address space poisoned");
                Some(pause)
            } else {
                None
            };
        // SAFETY: 代码与 16 KiB 非均匀/旁观降级相关编辑均在暂停下执行并随后撤下相交产物的原生准入；
        // Unusable 由下方停止本地址空间的执行。
        let result =
            unsafe { space.apply_mapping_syscall_with_suspend(number, args, pause.is_some()) };
        let flushed_for_idle = self.sync_code_after_edit(
            &mut space,
            range.clone(),
            full_guest_unmap && result.is_ok(),
            pause.is_some(),
            grants_exec,
        )?;
        if !matches!(result, Err(MappingError::Unusable { .. })) {
            let config = space.execution_config();
            self.set_execution_isa(config.map_or(0, |config| config.isa));
            self.set_native_code_config(
                config.map_or(0, |config| config.native_code_bitmap),
                config.map_or(0, |config| config.native_code_va_limit),
            );
            // 编辑按区间簿重设了宿主权限；仍可写可执行的监视页重新去写。
            space.rewatch_code(range)?;
        } else {
            // 无暂停的数据编辑失败时，执行者可能在通知到达前仍在运行。
            self.control.request_stop()?;
            self.notify()?;
        }
        drop(space);
        if let Some(pause) = pause {
            pause.resume()?;
        }
        if flushed_for_idle {
            crate::runtime::purge_thread_heap();
            self.control.request_collect();
            self.notify()?;
        }
        match result {
            Ok(value) => Ok(value),
            Err(MappingError::System(error)) => {
                Ok(-i64::from(error.raw_os_error().unwrap_or(libc::EIO)))
            }
            Err(error @ MappingError::Unusable { .. }) => Err(io::Error::other(error)),
        }
    }

    fn enabling_x64(&self, space: &AddressSpace, number: libc::c_long, args: [u64; 6]) -> bool {
        if number != libc::SYS_mmap {
            return false;
        }
        if crate::runtime::atomic_sync::is_enabled() && space.execution_config().is_some() {
            return false;
        }
        let Ok(flags) = i32::try_from(args[3]) else {
            return false;
        };
        if flags & libc::MAP_ANONYMOUS != 0 {
            return false;
        }
        self.files
            .get(args[4])
            .is_ok_and(|resource| resource.execution().is_some())
    }

    fn membarrier(args: [u64; 6]) -> i64 {
        // SAFETY: 向内核转发 membarrier 参数；不涉及本进程内存别名或生命周期变更。
        let result = unsafe {
            libc::syscall(
                libc::SYS_membarrier,
                args[0],
                args[1],
                args[2],
                args[3],
                args[4],
                args[5],
            )
        };
        if result < 0 {
            -i64::from(
                io::Error::last_os_error()
                    .raw_os_error()
                    .expect("syscall errno"),
            )
        } else {
            result as i64
        }
    }

    fn sync_code_after_edit(
        &self,
        space: &mut AddressSpace,
        range: Range<u64>,
        full_guest_unmap: bool,
        paused: bool,
        grants_exec: bool,
    ) -> io::Result<bool> {
        if full_guest_unmap {
            let mut code = self.code.lock().expect("hosted code poisoned");
            // SAFETY: 写许可已排空全部执行者，且整段 guest 映射已移除。
            let flushed = unsafe { code.release_address_space() }?;
            self.clear_sentry_writes();
            self.clear_syscall_map();
            space.unwatch_all()?;
            return Ok(flushed);
        }
        if paused || grants_exec {
            // 失败也可能已提交前缀或移除旧投影。只撤下与编辑范围相交的产物，
            // 它们下一次从 Rust 入场时按实际字节与权限重验；新可读的延迟边同理。
            // 同步推进 revision，使 grants_exec && !paused 期间锁外并发编译出的陈旧 deferred 产物重试。
            let mut code = self.code.lock().expect("hosted code poisoned");
            code.unadmit(range);
            code.synchronized()?;
            if paused {
                // 写许可已排空全部执行者，已撤销产物不再被任何线程使用。
                code.release_retired();
            }
        }
        Ok(false)
    }
}
