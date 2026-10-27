//! x86_64 Linux syscall 到当前 A64 guest 的编号、标志和返回布局转换。
use crate::abi::{X64RT_RAX, X64rtControl};
use zerocopy::{Immutable, IntoBytes};

const RDI: usize = 7;
const RSI: usize = 6;
const RDX: usize = 2;
const R10: usize = 10;
const R8: usize = 8;
const R9: usize = 9;
const FS: usize = 2;
const GS: usize = 3;
const X64_AT_FDCWD: i32 = -100;
const X64_AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const X64_MAP_32BIT: u64 = 0x40;
const X64_O_DIRECT: u64 = 0x4000;
const X64_O_LARGEFILE: u64 = 0x8000;
const X64_O_DIRECTORY: u64 = 0x10000;
const X64_O_NOFOLLOW: u64 = 0x20000;
const ARCH_SET_GS: u64 = 0x1001;
const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;
const ARCH_GET_GS: u64 = 0x1004;
const ARCH_GET_CPUID: u64 = 0x1011;
const MAX_X64_USER_ADDRESS: u64 = 0x0000_7fff_ffff_ffff;

type Result = core::result::Result<u64, i64>;

fn error_number(number: i32) -> i64 {
    -i64::from(number)
}

fn direct_number(number: u32) -> Option<libc::c_long> {
    Some(match number {
        0 => libc::SYS_read,
        1 => libc::SYS_write,
        3 => libc::SYS_close,
        8 => libc::SYS_lseek,
        10 => libc::SYS_mprotect,
        11 => libc::SYS_munmap,
        12 => libc::SYS_brk,
        17 => libc::SYS_pread64,
        18 => libc::SYS_pwrite64,
        19 => libc::SYS_readv,
        20 => libc::SYS_writev,
        24 => libc::SYS_sched_yield,
        25 => libc::SYS_mremap,
        28 => libc::SYS_madvise,
        32 => libc::SYS_dup,
        35 => libc::SYS_nanosleep,
        39 => libc::SYS_getpid,
        60 => libc::SYS_exit,
        231 => libc::SYS_exit_group,
        79 => libc::SYS_getcwd,
        102 => libc::SYS_getuid,
        104 => libc::SYS_getgid,
        107 => libc::SYS_geteuid,
        108 => libc::SYS_getegid,
        110 => libc::SYS_getppid,
        186 => libc::SYS_gettid,
        202 => libc::SYS_futex,
        217 => libc::SYS_getdents64,
        218 => libc::SYS_set_tid_address,
        228 => libc::SYS_clock_gettime,
        230 => libc::SYS_clock_nanosleep,
        267 => libc::SYS_readlinkat,
        269 => libc::SYS_faccessat,
        273 => libc::SYS_set_robust_list,
        302 => libc::SYS_prlimit64,
        318 => libc::SYS_getrandom,
        334 => libc::SYS_rseq,
        _ => return None,
    })
}

pub fn dispatch(control: &mut X64rtControl) {
    let number = control.x64.gpr[X64RT_RAX] as u32;
    let arguments = [
        control.x64.gpr[RDI],
        control.x64.gpr[RSI],
        control.x64.gpr[RDX],
        control.x64.gpr[R10],
        control.x64.gpr[R8],
        control.x64.gpr[R9],
    ];
    let result = if let Some(host) = direct_number(number) {
        call(host, arguments)
    } else {
        match number {
            2 => open_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
            ),
            4 => stat_at(X64_AT_FDCWD as u64, arguments[0], arguments[1], 0),
            5 => stat(arguments[0], arguments[1]),
            6 => stat_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                X64_AT_SYMLINK_NOFOLLOW,
            ),
            9 => mmap(arguments),
            21 => call(
                libc::SYS_faccessat,
                [X64_AT_FDCWD as u64, arguments[0], arguments[1], 0, 0, 0],
            ),
            33 => dup2(arguments[0], arguments[1]),
            63 => uname(arguments[0]),
            89 => call(
                libc::SYS_readlinkat,
                [
                    X64_AT_FDCWD as u64,
                    arguments[0],
                    arguments[1],
                    arguments[2],
                    0,
                    0,
                ],
            ),
            158 => arch_prctl(control, arguments[0], arguments[1]),
            257 => open_at(arguments[0], arguments[1], arguments[2], arguments[3]),
            262 => stat_at(arguments[0], arguments[1], arguments[2], arguments[3]),
            _ => {
                eprintln!(
                    "x64rt: unimplemented syscall number={number} pc={:#x} args={:x?}",
                    control.x64.pc, control.x64.gpr
                );
                Err(error_number(libc::ENOSYS))
            }
        }
    };
    control.x64.gpr[X64RT_RAX] = match result {
        Ok(value) => value,
        Err(error) => error as u64,
    };
}

fn call(number: libc::c_long, arguments: [u64; 6]) -> Result {
    // SAFETY: 每个number由上方对应ABI分支选择；六个u64按A64 syscall寄存器顺序传递。
    let result = unsafe {
        libc::syscall(
            number,
            arguments[0],
            arguments[1],
            arguments[2],
            arguments[3],
            arguments[4],
            arguments[5],
        )
    };
    if result == -1 {
        // SAFETY: 当前A64 guest线程的libc已初始化errno；只在syscall失败时读取。
        Err(error_number(unsafe { *libc::__errno_location() }))
    } else {
        Ok(result as u64)
    }
}

fn dup2(oldfd: u64, newfd: u64) -> Result {
    if oldfd == newfd {
        call(libc::SYS_fcntl, [oldfd, libc::F_GETFD as u64, 0, 0, 0, 0])?;
        return Ok(oldfd);
    }
    call(libc::SYS_dup3, [oldfd, newfd, 0, 0, 0, 0])
}

fn open_at(directory: u64, path: u64, flags: u64, mode: u64) -> Result {
    call(
        libc::SYS_openat,
        [directory, path, open_flags(flags), mode, 0, 0],
    )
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

fn mmap(arguments: [u64; 6]) -> Result {
    if arguments[3] & X64_MAP_32BIT != 0 {
        return Err(error_number(libc::ENOSYS));
    }
    call(libc::SYS_mmap, arguments)
}

fn arch_prctl(control: &mut X64rtControl, operation: u64, address: u64) -> Result {
    match operation {
        ARCH_SET_FS | ARCH_SET_GS => {
            if address > MAX_X64_USER_ADDRESS {
                return Err(error_number(libc::EPERM));
            }
            control.x64.tls[if operation == ARCH_SET_FS { FS } else { GS }] = address;
            Ok(0)
        }
        ARCH_GET_FS | ARCH_GET_GS => {
            let slot = if operation == ARCH_GET_FS { FS } else { GS };
            copy_to_user(address, &control.x64.tls[slot].to_ne_bytes())?;
            Ok(0)
        }
        ARCH_GET_CPUID => Ok(1),
        _ => Err(error_number(libc::EINVAL)),
    }
}

fn uname(address: u64) -> Result {
    let mut value = X64Utsname::default();
    call(libc::SYS_uname, [(&raw mut value) as u64, 0, 0, 0, 0, 0])?;
    value.machine = [0; 65];
    value.machine[..7].copy_from_slice(b"x86_64\0");
    copy_to_user(address, value.as_bytes())?;
    Ok(0)
}

fn stat(fd: u64, address: u64) -> Result {
    stat_output(address, |output| {
        call(libc::SYS_fstat, [fd, output, 0, 0, 0, 0])
    })
}

fn stat_at(directory: u64, path: u64, address: u64, flags: u64) -> Result {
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

fn copy_to_user(address: u64, bytes: &[u8]) -> Result {
    let local = libc::iovec {
        iov_base: bytes.as_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let remote = libc::iovec {
        iov_base: address as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let copied = call(
        libc::SYS_process_vm_writev,
        [
            u64::from(std::process::id()),
            (&raw const local) as u64,
            1,
            (&raw const remote) as u64,
            1,
            0,
        ],
    )?;
    if copied != bytes.len() as u64 {
        return Err(error_number(libc::EFAULT));
    }
    Ok(copied)
}

#[derive(Immutable, IntoBytes)]
#[repr(C)]
struct X64Utsname {
    sysname: [u8; 65],
    nodename: [u8; 65],
    release: [u8; 65],
    version: [u8; 65],
    machine: [u8; 65],
    domainname: [u8; 65],
}

impl Default for X64Utsname {
    fn default() -> Self {
        Self {
            sysname: [0; 65],
            nodename: [0; 65],
            release: [0; 65],
            version: [0; 65],
            machine: [0; 65],
            domainname: [0; 65],
        }
    }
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

const _: () = assert!(size_of::<X64Utsname>() == 390);
const _: () = assert!(size_of::<X64Stat>() == 144);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_numbers_and_open_flags_follow_the_x64_to_a64_abi() {
        assert_eq!(direct_number(0), Some(63));
        assert_eq!(direct_number(1), Some(64));
        assert_eq!(direct_number(202), Some(98));
        assert_eq!(direct_number(334), Some(293));
        assert_eq!(direct_number(60), Some(93));
        assert_eq!(direct_number(231), Some(94));
        assert_eq!(direct_number(9), None);
        assert_eq!(direct_number(257), None);
        for flags in [0, 1, 2, 64, 128, 256, 512, 1024, 2048, 4096, 0x80000] {
            assert_eq!(open_flags(flags), flags);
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
        assert_eq!(open_flags(input | 0x2000), expected | 0x2000);
    }

    #[test]
    fn stat_and_utsname_have_the_independent_x64_layout() {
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
        assert_eq!(core::mem::offset_of!(X64Utsname, machine), 260);
        assert_eq!(core::mem::offset_of!(X64Utsname, domainname), 325);
    }

    #[test]
    fn dup2_checks_same_fd_validity_and_rejects_an_invalid_same_fd() {
        let path = c"/dev/null";
        let fd = open_at(X64_AT_FDCWD as u64, path.as_ptr() as u64, 0, 0).unwrap();
        assert_eq!(dup2(fd, fd), Ok(fd));
        assert_eq!(dup2(u64::MAX, u64::MAX), Err(error_number(libc::EBADF)));
        assert_eq!(call(libc::SYS_close, [fd, 0, 0, 0, 0, 0]), Ok(0));
    }

    #[test]
    fn arch_prctl_updates_only_x64_tls_and_rejects_noncanonical_bases() {
        let mut control = X64rtControl::new(0, 0);
        assert_eq!(arch_prctl(&mut control, ARCH_SET_FS, 0x1234), Ok(0));
        assert_eq!(arch_prctl(&mut control, ARCH_SET_GS, 0x5678), Ok(0));
        assert_eq!(control.x64.tls[FS..=GS], [0x1234, 0x5678]);
        assert_eq!(arch_prctl(&mut control, ARCH_GET_CPUID, 0), Ok(1));
        assert_eq!(
            arch_prctl(&mut control, ARCH_SET_FS, MAX_X64_USER_ADDRESS + 1),
            Err(error_number(libc::EPERM))
        );
        assert_eq!(control.x64.tls[FS..=GS], [0x1234, 0x5678]);
        assert_eq!(
            arch_prctl(&mut control, 0x3001, 3),
            Err(error_number(libc::EINVAL))
        );
    }
}
