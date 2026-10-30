//! x86_64 Linux syscall 到当前 A64 guest 的编号、标志和返回布局转换。
mod file;
mod time;
mod wait;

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
pub(super) const X64_AT_FDCWD: i32 = -100;
pub(super) const X64_AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const X64_MAP_32BIT: u64 = 0x40;
const ARCH_SET_GS: u64 = 0x1001;
const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;
const ARCH_GET_GS: u64 = 0x1004;
const ARCH_GET_CPUID: u64 = 0x1011;
pub(super) const MAX_X64_USER_ADDRESS: u64 = 0x0000_7fff_ffff_ffff;

pub(super) type Result = core::result::Result<u64, i64>;

pub(super) fn error_number(number: i32) -> i64 {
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
        16 => libc::SYS_ioctl,
        17 => libc::SYS_pread64,
        18 => libc::SYS_pwrite64,
        19 => libc::SYS_readv,
        20 => libc::SYS_writev,
        24 => libc::SYS_sched_yield,
        25 => libc::SYS_mremap,
        26 => libc::SYS_msync,
        27 => libc::SYS_mincore,
        28 => libc::SYS_madvise,
        29 => libc::SYS_shmget,
        30 => libc::SYS_shmat,
        31 => libc::SYS_shmctl,
        32 => libc::SYS_dup,
        35 => libc::SYS_nanosleep,
        36 => libc::SYS_getitimer,
        38 => libc::SYS_setitimer,
        39 => libc::SYS_getpid,
        40 => libc::SYS_sendfile,
        41 => libc::SYS_socket,
        42 => libc::SYS_connect,
        44 => libc::SYS_sendto,
        45 => libc::SYS_recvfrom,
        46 => libc::SYS_sendmsg,
        47 => libc::SYS_recvmsg,
        48 => libc::SYS_shutdown,
        49 => libc::SYS_bind,
        50 => libc::SYS_listen,
        51 => libc::SYS_getsockname,
        52 => libc::SYS_getpeername,
        53 => libc::SYS_socketpair,
        54 => libc::SYS_setsockopt,
        55 => libc::SYS_getsockopt,
        62 => libc::SYS_kill,
        64 => libc::SYS_semget,
        65 => libc::SYS_semop,
        66 => libc::SYS_semctl,
        67 => libc::SYS_shmdt,
        73 => libc::SYS_flock,
        74 => libc::SYS_fsync,
        75 => libc::SYS_fdatasync,
        76 => libc::SYS_truncate,
        77 => libc::SYS_ftruncate,
        231 => libc::SYS_exit_group,
        234 => libc::SYS_tgkill,
        79 => libc::SYS_getcwd,
        80 => libc::SYS_chdir,
        81 => libc::SYS_fchdir,
        91 => libc::SYS_fchmod,
        93 => libc::SYS_fchown,
        95 => libc::SYS_umask,
        96 => libc::SYS_gettimeofday,
        97 => libc::SYS_getrlimit,
        98 => libc::SYS_getrusage,
        99 => libc::SYS_sysinfo,
        100 => libc::SYS_times,
        102 => libc::SYS_getuid,
        104 => libc::SYS_getgid,
        105 => libc::SYS_setuid,
        106 => libc::SYS_setgid,
        107 => libc::SYS_geteuid,
        108 => libc::SYS_getegid,
        109 => libc::SYS_setpgid,
        110 => libc::SYS_getppid,
        112 => libc::SYS_setsid,
        113 => libc::SYS_setreuid,
        114 => libc::SYS_setregid,
        115 => libc::SYS_getgroups,
        116 => libc::SYS_setgroups,
        117 => libc::SYS_setresuid,
        118 => libc::SYS_getresuid,
        119 => libc::SYS_setresgid,
        120 => libc::SYS_getresgid,
        121 => libc::SYS_getpgid,
        122 => libc::SYS_setfsuid,
        123 => libc::SYS_setfsgid,
        124 => libc::SYS_getsid,
        125 => libc::SYS_capget,
        126 => libc::SYS_capset,
        129 => libc::SYS_rt_sigqueueinfo,
        135 => libc::SYS_personality,
        137 => libc::SYS_statfs,
        138 => libc::SYS_fstatfs,
        142 => libc::SYS_sched_setparam,
        143 => libc::SYS_sched_getparam,
        144 => libc::SYS_sched_setscheduler,
        145 => libc::SYS_sched_getscheduler,
        146 => libc::SYS_sched_get_priority_max,
        147 => libc::SYS_sched_get_priority_min,
        148 => libc::SYS_sched_rr_get_interval,
        149 => libc::SYS_mlock,
        150 => libc::SYS_munlock,
        151 => libc::SYS_mlockall,
        152 => libc::SYS_munlockall,
        157 => libc::SYS_prctl,
        160 => libc::SYS_setrlimit,
        186 => libc::SYS_gettid,
        187 => libc::SYS_readahead,
        202 => libc::SYS_futex,
        203 => libc::SYS_sched_setaffinity,
        204 => libc::SYS_sched_getaffinity,
        217 => libc::SYS_getdents64,
        220 => libc::SYS_semtimedop,
        221 => libc::SYS_fadvise64,
        222 => libc::SYS_timer_create,
        223 => libc::SYS_timer_settime,
        224 => libc::SYS_timer_gettime,
        225 => libc::SYS_timer_getoverrun,
        226 => libc::SYS_timer_delete,
        218 => libc::SYS_set_tid_address,
        228 => libc::SYS_clock_gettime,
        229 => libc::SYS_clock_getres,
        230 => libc::SYS_clock_nanosleep,
        240 => libc::SYS_mq_open,
        241 => libc::SYS_mq_unlink,
        242 => libc::SYS_mq_timedsend,
        243 => libc::SYS_mq_timedreceive,
        244 => libc::SYS_mq_notify,
        245 => libc::SYS_mq_getsetattr,
        254 => libc::SYS_inotify_add_watch,
        255 => libc::SYS_inotify_rm_watch,
        259 => libc::SYS_mknodat,
        267 => libc::SYS_readlinkat,
        269 => libc::SYS_faccessat,
        270 => libc::SYS_pselect6,
        271 => libc::SYS_ppoll,
        273 => libc::SYS_set_robust_list,
        274 => libc::SYS_get_robust_list,
        275 => libc::SYS_splice,
        276 => libc::SYS_tee,
        277 => libc::SYS_sync_file_range,
        278 => libc::SYS_vmsplice,
        280 => libc::SYS_utimensat,
        283 => libc::SYS_timerfd_create,
        285 => libc::SYS_fallocate,
        286 => libc::SYS_timerfd_settime,
        287 => libc::SYS_timerfd_gettime,
        288 => libc::SYS_accept4,
        289 => libc::SYS_signalfd4,
        290 => libc::SYS_eventfd2,
        291 => libc::SYS_epoll_create1,
        293 => libc::SYS_pipe2,
        294 => libc::SYS_inotify_init1,
        295 => libc::SYS_preadv,
        296 => libc::SYS_pwritev,
        297 => libc::SYS_rt_tgsigqueueinfo,
        302 => libc::SYS_prlimit64,
        306 => libc::SYS_syncfs,
        309 => libc::SYS_getcpu,
        310 => libc::SYS_process_vm_readv,
        311 => libc::SYS_process_vm_writev,
        314 => libc::SYS_sched_setattr,
        315 => libc::SYS_sched_getattr,
        316 => libc::SYS_renameat2,
        318 => libc::SYS_getrandom,
        319 => libc::SYS_memfd_create,
        324 => libc::SYS_membarrier,
        325 => libc::SYS_mlock2,
        326 => libc::SYS_copy_file_range,
        327 => libc::SYS_preadv2,
        328 => libc::SYS_pwritev2,
        332 => libc::SYS_statx,
        334 => libc::SYS_rseq,
        424 => libc::SYS_pidfd_send_signal,
        434 => libc::SYS_pidfd_open,
        436 => libc::SYS_close_range,
        438 => libc::SYS_pidfd_getfd,
        439 => libc::SYS_faccessat2,
        _ => return None,
    })
}

pub fn dispatch(control: &mut X64rtControl) -> Option<*mut X64rtControl> {
    let number = control.x64.gpr[X64RT_RAX] as u32;
    if number == 15 {
        if let Err(error) = super::signal::rt_sigreturn(control) {
            super::signal::force_sigsegv(error);
        }
        return None;
    }
    let arguments = [
        control.x64.gpr[RDI],
        control.x64.gpr[RSI],
        control.x64.gpr[RDX],
        control.x64.gpr[R10],
        control.x64.gpr[R8],
        control.x64.gpr[R9],
    ];
    if number == 60 {
        super::thread::exit(arguments[0]);
    }
    if number == 56 {
        return super::thread::clone(control, arguments);
    }
    if number == 57 {
        return super::thread::clone(control, [libc::SIGCHLD as u64, 0, 0, 0, 0, 0]);
    }
    if number == 58 {
        return super::thread::vfork(control);
    }
    if number == 435 {
        return super::thread::clone3(control, arguments[0], arguments[1]);
    }
    let result = if let Some(host) = direct_number(number) {
        call(host, arguments)
    } else {
        match number {
            2 => file::open_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
            ),
            4 => file::stat_at(X64_AT_FDCWD as u64, arguments[0], arguments[1], 0),
            5 => file::stat(arguments[0], arguments[1]),
            6 => file::stat_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                X64_AT_SYMLINK_NOFOLLOW,
            ),
            7 => wait::poll(arguments),
            9 => mmap(arguments),
            12 => Ok(super::brk::change(arguments[0])),
            13 => {
                super::signal::rt_sigaction(arguments[0], arguments[1], arguments[2], arguments[3])
            }
            14 => super::signal::rt_sigprocmask(
                arguments[0],
                arguments[1],
                arguments[2],
                arguments[3],
            ),
            21 => call(
                libc::SYS_faccessat,
                [X64_AT_FDCWD as u64, arguments[0], arguments[1], 0, 0, 0],
            ),
            22 => call(libc::SYS_pipe2, [arguments[0], 0, 0, 0, 0, 0]),
            23 => wait::select(arguments),
            33 => file::dup2(arguments[0], arguments[1]),
            37 => time::alarm(arguments[0]),
            43 => call(
                libc::SYS_accept4,
                [arguments[0], arguments[1], arguments[2], 0, 0, 0],
            ),
            59 => super::exec::execute(arguments[0], arguments[1], arguments[2]),
            61 => super::thread::wait4(arguments),
            63 => uname(arguments[0]),
            72 => file::fcntl(arguments),
            82 => file::rename_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                X64_AT_FDCWD as u64,
                arguments[1],
            ),
            83 => file::mkdir_at(X64_AT_FDCWD as u64, arguments[0], arguments[1]),
            84 => file::unlink_at(X64_AT_FDCWD as u64, arguments[0], libc::AT_REMOVEDIR as u64),
            86 => file::link_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                X64_AT_FDCWD as u64,
                arguments[1],
                0,
            ),
            85 => file::readlink_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
            ),
            87 => file::unlink_at(X64_AT_FDCWD as u64, arguments[0], 0),
            88 => file::symlink_at(arguments[0], X64_AT_FDCWD as u64, arguments[1]),
            89 => file::readlink_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
            ),
            90 => file::chmod_at(X64_AT_FDCWD as u64, arguments[0], arguments[1]),
            92 => file::chown_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
                0,
            ),
            94 => file::chown_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
                X64_AT_SYMLINK_NOFOLLOW,
            ),
            111 => call(libc::SYS_getpgid, [0, 0, 0, 0, 0, 0]),
            127 => super::signal::rt_sigpending(arguments[0]),
            130 => super::signal::rt_sigsuspend(control, arguments[0], arguments[1]),
            131 => super::signal::rt_sigaltstack(control, arguments[0], arguments[1]),
            132 => file::utime(arguments[0], arguments[1]),
            133 => file::mknod_at(
                X64_AT_FDCWD as u64,
                arguments[0],
                arguments[1],
                arguments[2],
            ),
            158 => arch_prctl(control, arguments[0], arguments[1]),
            201 => time::time(arguments[0]),
            213 => wait::epoll_create(arguments[0]),
            232 => wait::epoll_wait(arguments),
            233 => wait::epoll_ctl(arguments),
            235 => file::utimes_at(X64_AT_FDCWD as u64, arguments[0], arguments[1]),
            247 => super::thread::waitid(arguments),
            253 => wait::inotify_init(),
            257 => file::open_at(arguments[0], arguments[1], arguments[2], arguments[3]),
            258 => file::mkdir_at(arguments[0], arguments[1], arguments[2]),
            260 => file::chown_at(
                arguments[0],
                arguments[1],
                arguments[2],
                arguments[3],
                arguments[4],
            ),
            261 => file::utimes_at(arguments[0], arguments[1], arguments[2]),
            262 => file::stat_at(arguments[0], arguments[1], arguments[2], arguments[3]),
            263 => file::unlink_at(arguments[0], arguments[1], arguments[2]),
            264 => file::rename_at(arguments[0], arguments[1], arguments[2], arguments[3]),
            265 => file::link_at(
                arguments[0],
                arguments[1],
                arguments[2],
                arguments[3],
                arguments[4],
            ),
            266 => file::symlink_at(arguments[0], arguments[1], arguments[2]),
            268 => file::chmod_at(arguments[0], arguments[1], arguments[2]),
            281 => wait::epoll_pwait(arguments),
            282 => wait::signalfd(arguments),
            284 => wait::eventfd(arguments[0]),
            322 => super::exec::execute_at(
                arguments[0],
                arguments[1],
                arguments[2],
                arguments[3],
                arguments[4],
            ),
            437 => file::open_at2(arguments),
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
    None
}

pub(super) fn call(number: libc::c_long, arguments: [u64; 6]) -> Result {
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

pub(super) fn copy_from_user(address: u64, bytes: &mut [u8]) -> Result {
    let local = libc::iovec {
        iov_base: bytes.as_mut_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let remote = libc::iovec {
        iov_base: address as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let copied = call(
        libc::SYS_process_vm_readv,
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

pub(super) fn copy_to_user(address: u64, bytes: &[u8]) -> Result {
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

const _: () = assert!(size_of::<X64Utsname>() == 390);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_numbers_follow_the_x64_to_a64_abi() {
        assert_eq!(direct_number(0), Some(63));
        assert_eq!(direct_number(1), Some(64));
        assert_eq!(direct_number(202), Some(98));
        assert_eq!(direct_number(240), Some(libc::SYS_mq_open));
        assert_eq!(direct_number(241), Some(libc::SYS_mq_unlink));
        assert_eq!(direct_number(242), Some(libc::SYS_mq_timedsend));
        assert_eq!(direct_number(243), Some(libc::SYS_mq_timedreceive));
        assert_eq!(direct_number(244), Some(libc::SYS_mq_notify));
        assert_eq!(direct_number(245), Some(libc::SYS_mq_getsetattr));
        assert_eq!(direct_number(129), Some(libc::SYS_rt_sigqueueinfo));
        assert_eq!(direct_number(297), Some(libc::SYS_rt_tgsigqueueinfo));
        assert_eq!(direct_number(334), Some(293));
        assert_eq!(direct_number(60), Some(93));
        assert_eq!(direct_number(231), Some(94));
        assert_eq!(direct_number(9), None);
        assert_eq!(direct_number(257), None);
    }

    #[test]
    fn utsname_has_the_independent_x64_layout() {
        assert_eq!(core::mem::offset_of!(X64Utsname, machine), 260);
        assert_eq!(core::mem::offset_of!(X64Utsname, domainname), 325);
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
