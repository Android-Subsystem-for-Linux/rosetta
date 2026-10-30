//! x64 FD、路径、namespace 与元数据 ABI；跨架构标志和布局只在这里转换。
use super::{Result, call, copy_from_user, copy_to_user, error_number};
use zerocopy::{Immutable, IntoBytes};

const X64_O_DIRECT: u64 = 0x4000;
const X64_O_LARGEFILE: u64 = 0x8000;
const X64_O_DIRECTORY: u64 = 0x10000;
const X64_O_NOFOLLOW: u64 = 0x20000;

pub(super) fn dup2(oldfd: u64, newfd: u64) -> Result {
    if oldfd == newfd {
        call(libc::SYS_fcntl, [oldfd, libc::F_GETFD as u64, 0, 0, 0, 0])?;
        return Ok(oldfd);
    }
    call(libc::SYS_dup3, [oldfd, newfd, 0, 0, 0, 0])
}

pub(super) fn fcntl(arguments: [u64; 6]) -> Result {
    let command = arguments[1] as i32;
    if !matches!(
        command,
        libc::F_DUPFD
            | libc::F_GETFD
            | libc::F_SETFD
            | libc::F_DUPFD_CLOEXEC
            | libc::F_GETFL
            | libc::F_SETFL
            | libc::F_ADD_SEALS
            | libc::F_GET_SEALS
            | libc::F_GETPIPE_SZ
            | libc::F_SETPIPE_SZ
            | libc::F_GETLK
            | libc::F_SETLK
            | libc::F_SETLKW
            | libc::F_OFD_GETLK
            | libc::F_OFD_SETLK
            | libc::F_OFD_SETLKW
    ) {
        return Err(error_number(libc::ENOSYS));
    }
    let argument = if command == libc::F_SETFL {
        open_flags(arguments[2])
    } else {
        arguments[2]
    };
    let result = call(
        libc::SYS_fcntl,
        [arguments[0], arguments[1], argument, 0, 0, 0],
    )?;
    if command == libc::F_GETFL {
        Ok(open_flags_from_a64(result))
    } else {
        Ok(result)
    }
}

pub(super) fn open_at(directory: u64, path: u64, flags: u64, mode: u64) -> Result {
    call(
        libc::SYS_openat,
        [directory, path, open_flags(flags), mode, 0, 0],
    )
}

pub(super) fn open_at2(arguments: [u64; 6]) -> Result {
    if arguments[3] != 24 {
        return Err(error_number(libc::ENOSYS));
    }
    let mut bytes = [0; 24];
    copy_from_user(arguments[2], &mut bytes)?;
    let mut how = core::array::from_fn::<_, 3, _>(|index| {
        u64::from_ne_bytes(bytes[index * 8..index * 8 + 8].try_into().unwrap())
    });
    how[0] = open_flags(how[0]);
    call(
        libc::SYS_openat2,
        [arguments[0], arguments[1], &raw const how as u64, 24, 0, 0],
    )
}

pub(super) fn mkdir_at(directory: u64, path: u64, mode: u64) -> Result {
    call(libc::SYS_mkdirat, [directory, path, mode, 0, 0, 0])
}

pub(super) fn mknod_at(directory: u64, path: u64, mode: u64, device: u64) -> Result {
    call(libc::SYS_mknodat, [directory, path, mode, device, 0, 0])
}

pub(super) fn rename_at(
    old_directory: u64,
    old_path: u64,
    new_directory: u64,
    new_path: u64,
) -> Result {
    call(
        libc::SYS_renameat,
        [old_directory, old_path, new_directory, new_path, 0, 0],
    )
}

pub(super) fn link_at(
    old_directory: u64,
    old_path: u64,
    new_directory: u64,
    new_path: u64,
    flags: u64,
) -> Result {
    call(
        libc::SYS_linkat,
        [old_directory, old_path, new_directory, new_path, flags, 0],
    )
}

pub(super) fn symlink_at(target: u64, directory: u64, path: u64) -> Result {
    call(libc::SYS_symlinkat, [target, directory, path, 0, 0, 0])
}

pub(super) fn readlink_at(directory: u64, path: u64, buffer: u64, size: u64) -> Result {
    call(libc::SYS_readlinkat, [directory, path, buffer, size, 0, 0])
}

pub(super) fn unlink_at(directory: u64, path: u64, flags: u64) -> Result {
    call(libc::SYS_unlinkat, [directory, path, flags, 0, 0, 0])
}

pub(super) fn chmod_at(directory: u64, path: u64, mode: u64) -> Result {
    call(libc::SYS_fchmodat, [directory, path, mode, 0, 0, 0])
}

pub(super) fn chown_at(directory: u64, path: u64, uid: u64, gid: u64, flags: u64) -> Result {
    call(libc::SYS_fchownat, [directory, path, uid, gid, flags, 0])
}

pub(super) fn utime(path: u64, address: u64) -> Result {
    let times = if address == 0 {
        None
    } else {
        let mut bytes = [0; 16];
        copy_from_user(address, &mut bytes)?;
        Some(core::array::from_fn::<_, 2, _>(|index| libc::timespec {
            tv_sec: i64::from_ne_bytes(bytes[index * 8..index * 8 + 8].try_into().unwrap()),
            tv_nsec: 0,
        }))
    };
    update_times(super::X64_AT_FDCWD as u64, path, times)
}

pub(super) fn utimes_at(directory: u64, path: u64, address: u64) -> Result {
    let times = if address == 0 {
        None
    } else {
        let mut bytes = [0; 32];
        copy_from_user(address, &mut bytes)?;
        let convert = |index: usize| {
            let seconds = i64::from_ne_bytes(bytes[index * 16..index * 16 + 8].try_into().unwrap());
            let micros =
                i64::from_ne_bytes(bytes[index * 16 + 8..index * 16 + 16].try_into().unwrap());
            if !(0..1_000_000).contains(&micros) {
                return Err(error_number(libc::EINVAL));
            }
            Ok(libc::timespec {
                tv_sec: seconds,
                tv_nsec: micros * 1000,
            })
        };
        Some([convert(0)?, convert(1)?])
    };
    update_times(directory, path, times)
}

fn update_times(directory: u64, path: u64, times: Option<[libc::timespec; 2]>) -> Result {
    let address = times.as_ref().map_or(0, |value| value.as_ptr() as u64);
    call(libc::SYS_utimensat, [directory, path, address, 0, 0, 0])
}

fn open_flags(flags: u64) -> u64 {
    let changed = X64_O_DIRECT | X64_O_LARGEFILE | X64_O_DIRECTORY | X64_O_NOFOLLOW;
    let mut result = flags & !changed;
    for (x64, a64) in [
        (X64_O_DIRECT, libc::O_DIRECT as u64),
        (X64_O_LARGEFILE, libc::O_LARGEFILE as u64),
        (X64_O_DIRECTORY, libc::O_DIRECTORY as u64),
        (X64_O_NOFOLLOW, libc::O_NOFOLLOW as u64),
    ] {
        if flags & x64 != 0 {
            result |= a64;
        }
    }
    result
}

fn open_flags_from_a64(flags: u64) -> u64 {
    let changed =
        (libc::O_DIRECT | libc::O_LARGEFILE | libc::O_DIRECTORY | libc::O_NOFOLLOW) as u64;
    let mut result = flags & !changed;
    for (x64, a64) in [
        (X64_O_DIRECT, libc::O_DIRECT as u64),
        (X64_O_LARGEFILE, libc::O_LARGEFILE as u64),
        (X64_O_DIRECTORY, libc::O_DIRECTORY as u64),
        (X64_O_NOFOLLOW, libc::O_NOFOLLOW as u64),
    ] {
        if flags & a64 != 0 {
            result |= x64;
        }
    }
    result
}

pub(super) fn stat(fd: u64, address: u64) -> Result {
    stat_output(address, |output| {
        call(libc::SYS_fstat, [fd, output, 0, 0, 0, 0])
    })
}

pub(super) fn stat_at(directory: u64, path: u64, address: u64, flags: u64) -> Result {
    stat_output(address, |output| {
        call(libc::SYS_newfstatat, [directory, path, output, flags, 0, 0])
    })
}

fn stat_output(address: u64, query: impl FnOnce(u64) -> Result) -> Result {
    // SAFETY: libc::stat的所有字段和填充都允许零位模式；内核成功后初始化该结构。
    let mut source: libc::stat = unsafe { core::mem::zeroed() };
    query((&raw mut source) as u64)?;
    let output = X64Stat {
        dev: source.st_dev,
        ino: source.st_ino,
        nlink: u64::from(source.st_nlink),
        mode: source.st_mode,
        uid: source.st_uid,
        gid: source.st_gid,
        rdev: source.st_rdev,
        size: source.st_size,
        blksize: i64::from(source.st_blksize),
        blocks: source.st_blocks,
        atime: [source.st_atime, source.st_atime_nsec],
        mtime: [source.st_mtime, source.st_mtime_nsec],
        ctime: [source.st_ctime, source.st_ctime_nsec],
        ..X64Stat::default()
    };
    copy_to_user(address, output.as_bytes())?;
    Ok(0)
}

#[derive(Default, Immutable, IntoBytes)]
#[repr(C)]
struct X64Stat {
    dev: u64,
    ino: u64,
    nlink: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    pad0: u32,
    rdev: u64,
    size: i64,
    blksize: i64,
    blocks: i64,
    atime: [i64; 2],
    mtime: [i64; 2],
    ctime: [i64; 2],
    reserved: [u64; 3],
}

const _: () = assert!(size_of::<X64Stat>() == 144);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::syscall::X64_AT_FDCWD;

    #[test]
    fn open_flags_round_trip_between_the_x64_and_a64_abis() {
        for flags in [0, 1, 2, 64, 128, 256, 512, 1024, 2048, 4096, 0x80000] {
            assert_eq!(open_flags(flags), flags);
            assert_eq!(open_flags_from_a64(flags), flags);
        }
        let input = X64_O_DIRECT
            | X64_O_LARGEFILE
            | X64_O_DIRECTORY
            | X64_O_NOFOLLOW
            | libc::O_CLOEXEC as u64;
        let expected = (libc::O_DIRECT
            | libc::O_LARGEFILE
            | libc::O_DIRECTORY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC) as u64;
        assert_eq!(open_flags(input), expected);
        assert_eq!(open_flags_from_a64(expected), input);
        assert_eq!(open_flags(input | 0x2000), expected | 0x2000);
        assert_eq!(open_flags_from_a64(expected | 0x2000), input | 0x2000);
    }

    #[test]
    fn stat_has_the_independent_x64_layout() {
        assert_eq!(core::mem::offset_of!(X64Stat, nlink), 16);
        assert_eq!(core::mem::offset_of!(X64Stat, mode), 24);
        assert_eq!(core::mem::offset_of!(X64Stat, uid), 28);
        assert_eq!(core::mem::offset_of!(X64Stat, gid), 32);
        assert_eq!(core::mem::offset_of!(X64Stat, rdev), 40);
        assert_eq!(core::mem::offset_of!(X64Stat, size), 48);
        assert_eq!(core::mem::offset_of!(X64Stat, blksize), 56);
        assert_eq!(core::mem::offset_of!(X64Stat, blocks), 64);
        assert_eq!(core::mem::offset_of!(X64Stat, atime), 72);
        assert_eq!(core::mem::offset_of!(X64Stat, mtime), 88);
        assert_eq!(core::mem::offset_of!(X64Stat, ctime), 104);
        assert_eq!(core::mem::offset_of!(X64Stat, reserved), 120);
    }

    #[test]
    fn dup2_checks_same_fd_validity_and_rejects_an_invalid_same_fd() {
        let path = c"/dev/null";
        let fd = open_at(X64_AT_FDCWD as u64, path.as_ptr() as u64, 0, 0).unwrap();
        assert_eq!(dup2(fd, fd), Ok(fd));
        assert_eq!(dup2(u64::MAX, u64::MAX), Err(error_number(libc::EBADF)));
        assert_eq!(call(libc::SYS_close, [fd, 0, 0, 0, 0, 0]), Ok(0));
    }
}
