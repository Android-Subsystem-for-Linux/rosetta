//! 独立设备互通端：FD 3 由 Go 测试驱动显式交付，不进入产品协议。
use shim::runtime::{
    files::Table,
    memory::{AddressSpace, MappingError},
    syscall::Message,
};
use std::{
    io::{self, Read, Write},
    os::fd::{FromRawFd, OwnedFd},
    sync::{Arc, atomic::AtomicU32, mpsc},
    thread,
    time::Duration,
};

const PAGE: u64 = 4096;
const STUB: u64 = 1 << 47;

pub(super) fn run() -> io::Result<()> {
    // 仅此专用测试进程约定继承 FD 3。父进程保留自己的 FD 与共享视图。
    let file = Arc::new(unsafe { OwnedFd::from_raw_fd(3) });
    let table = Arc::new(Table::seeded(10, 1, file)?);
    let resource = table.get(10)?;
    let mut space = AddressSpace::new(65536, STUB..STUB + 2 * PAGE, table)?;
    for (page, protection) in [
        (0, libc::PROT_READ),
        (1, libc::PROT_READ | libc::PROT_WRITE),
    ] {
        unsafe {
            space.map([
                STUB + page * PAGE,
                PAGE,
                protection as u64,
                (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                10,
                page * PAGE,
            ])
        }
        .map_err(io::Error::other)?;
    }
    let message = unsafe { Message::new(&space, STUB, &resource, 0) }?;
    let stop = AtomicU32::new(0);
    thread::scope(|scope| -> io::Result<()> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let service_message = &message;
        let service_stop = &stop;
        let service_space = &mut space;
        let worker = scope.spawn(move || {
            ready_tx.send(()).map_err(io::Error::other)?;
            // 唯一原生线程持映射更新权；dispatch 明确拒绝覆盖仍在借用的协议页。
            unsafe {
                service_message.serve(service_stop, |number, arguments| {
                    dispatch(service_space, number, arguments)
                })
            }
        });
        ready_rx.recv().map_err(io::Error::other)?;
        let input = (|| {
            writeln!(io::stdout(), "READY")?;
            io::stdout().flush()?;
            io::stdin().read_to_end(&mut Vec::new())
        })();
        while !worker.is_finished() {
            if let Err(error) = message.wake_for_shutdown(&stop) {
                // 仅测试 peer 的不可恢复失败：不能先离开 scope 自动 join
                // 一个仍在等待的服务，也不能在读者退出前析构地址空间。
                eprintln!("syscall peer cancellation failed: {error}");
                std::process::exit(86);
            }
            thread::sleep(Duration::from_millis(1));
        }
        worker
            .join()
            .map_err(|_| io::Error::other("syscall service panicked"))??;
        input?;
        Ok(())
    })?;
    // 与 Go 同一 memfd 的双向完整页验证；不以仅返回 mmap 地址证明映射生效。
    let address = space.host_address(0x4000, PAGE)?;
    for index in 0..PAGE {
        let actual = unsafe { (address as *const u8).add(index as usize).read_volatile() };
        if actual != (index.wrapping_mul(37).wrapping_add(11) & 255) as u8 {
            return Err(io::Error::other("shared input pattern differs"));
        }
    }
    for (index, byte) in b"SHIMSYNC".iter().enumerate() {
        unsafe { (address as *mut u8).add(index).write_volatile(*byte) };
    }
    Ok(())
}

fn dispatch(space: &mut AddressSpace, number: u64, args: [u64; 6]) -> io::Result<i64> {
    let native = number as libc::c_long;
    if matches!(
        native,
        libc::SYS_mmap | libc::SYS_mprotect | libc::SYS_munmap
    ) {
        let Some(end) = args[0].checked_add(args[1]) else {
            return Ok(-i64::from(libc::EINVAL));
        };
        if args[0] < STUB + 2 * PAGE && end > STUB {
            return Ok(-i64::from(libc::EBUSY));
        }
    }
    let result = match native {
        libc::SYS_mmap => unsafe { space.map(args) }.map(|address| address as i64),
        libc::SYS_mprotect => match i32::try_from(args[2]) {
            Ok(protection) => unsafe { space.protect(args[0], args[1], protection) }.map(|()| 0),
            Err(_) => return Ok(-i64::from(libc::EINVAL)),
        },
        libc::SYS_munmap => unsafe { space.unmap(args[0], args[1]) }.map(|()| 0),
        libc::SYS_membarrier => {
            let value = unsafe {
                libc::syscall(native, args[0], args[1], args[2], args[3], args[4], args[5])
            };
            return Ok(if value < 0 {
                -i64::from(
                    io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO),
                )
            } else {
                value as i64
            });
        }
        _ => return Ok(-i64::from(libc::ENOSYS)),
    };
    match result {
        Ok(value) => Ok(value),
        Err(MappingError::System(error)) => {
            Ok(-i64::from(error.raw_os_error().unwrap_or(libc::EIO)))
        }
        Err(error @ MappingError::Unusable { .. }) => Err(io::Error::other(error)),
    }
}
