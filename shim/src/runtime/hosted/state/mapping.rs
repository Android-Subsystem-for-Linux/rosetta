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
        // 所有实际入场都持执行许可；先发布暂停并通知，再等待唯一映射编辑权。
        let pause = self.control.suspend(|| self.notify())?;
        let mut space = self.space.lock().expect("hosted address space poisoned");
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
        // 失败也可能已提交前缀或移除旧投影。writer 已排空 native 读者，
        // resume 前撤掉所有曾验证的 EXEC 准入；产物本身仍按实际字节保留。
        self.code
            .lock()
            .expect("hosted code poisoned")
            .clear_native();
        if matches!(result, Err(MappingError::Unusable { .. })) {
            self.control.request_stop()?;
            self.notify()?;
        }
        drop(space);
        pause.resume()?;
        match result {
            Ok(value) => Ok(value),
            Err(MappingError::System(error)) => {
                Ok(-i64::from(error.raw_os_error().unwrap_or(libc::EIO)))
            }
            Err(error @ MappingError::Unusable { .. }) => Err(io::Error::other(error)),
        }
    }
}
