use super::*;
use crate::runtime::memory::MappingError;

impl State {
    pub(in super::super) fn dispatch(&self, number: u64, args: [u64; 6]) -> io::Result<i64> {
        if number as libc::c_long == libc::SYS_membarrier {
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
            return Ok(if result < 0 {
                -i64::from(
                    io::Error::last_os_error()
                        .raw_os_error()
                        .expect("syscall errno"),
                )
            } else {
                result as i64
            });
        }
        if !matches!(
            number as libc::c_long,
            libc::SYS_mmap | libc::SYS_mprotect | libc::SYS_munmap
        ) {
            return Ok(-i64::from(libc::ENOSYS));
        }
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let range = args[0]..args[0].saturating_add(args[1]);
        let grants_exec =
            number as libc::c_long != libc::SYS_munmap && args[2] & libc::PROT_EXEC as u64 != 0;
        // 替换、解除或改变已有 guest 代码的编辑须在执行者排空后生效，与内核
        // 完成 TLB 失效后才返回的语义一致。只授予 EXEC 或只改数据页的编辑不会
        // 改变任何已准入产物的来源，与上游 stub 一样在执行中生效。暂停须先于 AS 锁。
        let pause = if space.edit_affects_code(args[0], args[1]) {
            drop(space);
            let pause = self.control.suspend(|| self.notify())?;
            space = self.space.lock().expect("hosted address space poisoned");
            Some(pause)
        } else {
            None
        };
        // SAFETY: 代码相关编辑在暂停下执行并随后撤下相交产物的原生准入；其余编辑
        // 不触及任何已准入产物的来源页。Unusable 由下方停止本地址空间的执行。
        let result = match number as libc::c_long {
            libc::SYS_mmap => unsafe { space.map(args) }.map(|address| address as i64),
            libc::SYS_mprotect => i32::try_from(args[2])
                .map_err(|_| MappingError::System(io::Error::from_raw_os_error(libc::EINVAL)))
                .and_then(|protection| {
                    unsafe { space.protect(args[0], args[1], protection) }.map(|()| 0)
                }),
            libc::SYS_munmap => unsafe { space.unmap(args[0], args[1]) }.map(|()| 0),
            _ => unreachable!(),
        };
        if pause.is_some() || grants_exec {
            // 失败也可能已提交前缀或移除旧投影。只撤下与编辑范围相交的产物，
            // 它们下一次从 Rust 入场时按实际字节与权限重验；新可读的延迟边同理。
            let mut code = self.code.lock().expect("hosted code poisoned");
            code.unadmit(range.clone());
            if pause.is_some() {
                // 写许可已排空全部执行者，已撤销产物不再被任何线程使用。
                code.release_retired();
            }
        }
        if !matches!(result, Err(MappingError::Unusable { .. })) {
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
        match result {
            Ok(value) => Ok(value),
            Err(MappingError::System(error)) => {
                Ok(-i64::from(error.raw_os_error().unwrap_or(libc::EIO)))
            }
            Err(error @ MappingError::Unusable { .. }) => Err(io::Error::other(error)),
        }
    }
}
