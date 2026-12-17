//! 可直接经 shim 发往 Sentry 的 x86_64 → ARM64 系统调用映射表。
//!
//! 仅收录在 Box64 `x64syscall.c` 中无结构体对齐转换、无标志位重映射且无进程状态
//! 副作用的直通系统调用；调试日志、滚动日志或 Wine 模式下返回全空表，使全部
//! SYSCALL 回落到 Box64 `EmuX64Syscall`。

use crate::ffi;
use asl_abi_shim::{EXECUTION_SYSCALL_NONE, EXECUTION_SYSCALL_SLOTS, ExecutionConfig};

/// (x86_64 系统调用号, ARM64 Linux 系统调用号)。
const DIRECT_SYSCALLS: &[(usize, libc::c_long)] = &[
    // I/O 与 FD（21）
    (0, libc::SYS_read),
    (1, libc::SYS_write),
    (3, libc::SYS_close),
    (8, libc::SYS_lseek),
    (17, libc::SYS_pread64),
    (18, libc::SYS_pwrite64),
    (19, libc::SYS_readv),
    (20, libc::SYS_writev),
    (40, libc::SYS_sendfile),
    (73, libc::SYS_flock),
    (74, libc::SYS_fsync),
    (77, libc::SYS_ftruncate),
    (217, libc::SYS_getdents64),
    (221, libc::SYS_fadvise64),
    (285, libc::SYS_fallocate),
    (292, libc::SYS_dup3),
    (326, libc::SYS_copy_file_range),
    (327, libc::SYS_preadv2),
    (328, libc::SYS_pwritev2),
    (332, libc::SYS_statx),
    (436, libc::SYS_close_range),
    // 同步、时间与调度（8）
    (24, libc::SYS_sched_yield),
    (35, libc::SYS_nanosleep),
    (96, libc::SYS_gettimeofday),
    (202, libc::SYS_futex),
    (228, libc::SYS_clock_gettime),
    (229, libc::SYS_clock_getres),
    (230, libc::SYS_clock_nanosleep),
    (324, libc::SYS_membarrier),
    // 身份与随机（11）
    (39, libc::SYS_getpid),
    (102, libc::SYS_getuid),
    (104, libc::SYS_getgid),
    (107, libc::SYS_geteuid),
    (108, libc::SYS_getegid),
    (110, libc::SYS_getppid),
    (121, libc::SYS_getpgid),
    (124, libc::SYS_getsid),
    (186, libc::SYS_gettid),
    (309, libc::SYS_getcpu),
    (318, libc::SYS_getrandom),
    // 内存、目录与属性（18）
    (12, libc::SYS_brk),
    (28, libc::SYS_madvise),
    (79, libc::SYS_getcwd),
    (80, libc::SYS_chdir),
    (91, libc::SYS_fchmod),
    (93, libc::SYS_fchown),
    (95, libc::SYS_umask),
    (137, libc::SYS_statfs),
    (138, libc::SYS_fstatfs),
    (258, libc::SYS_mkdirat),
    (260, libc::SYS_fchownat),
    (263, libc::SYS_unlinkat),
    (266, libc::SYS_symlinkat),
    (268, libc::SYS_fchmodat),
    (269, libc::SYS_faccessat),
    (280, libc::SYS_utimensat),
    (316, libc::SYS_renameat2),
    (439, libc::SYS_faccessat2),
    // 网络与事件/定时/内存 FD（19）
    (41, libc::SYS_socket),
    (42, libc::SYS_connect),
    (43, libc::SYS_accept),
    (44, libc::SYS_sendto),
    (45, libc::SYS_recvfrom),
    (46, libc::SYS_sendmsg),
    (47, libc::SYS_recvmsg),
    (49, libc::SYS_bind),
    (50, libc::SYS_listen),
    (51, libc::SYS_getsockname),
    (52, libc::SYS_getpeername),
    (53, libc::SYS_socketpair),
    (54, libc::SYS_setsockopt),
    (55, libc::SYS_getsockopt),
    (283, libc::SYS_timerfd_create),
    (286, libc::SYS_timerfd_settime),
    (288, libc::SYS_accept4),
    (290, libc::SYS_eventfd2),
    (319, libc::SYS_memfd_create),
];

/// 按当前 Box64 全局运行模式构建直通映射表。
///
/// # Safety
///
/// 必须在 Box64 全局环境初始化完成后调用。
pub unsafe fn direct_map() -> [u16; EXECUTION_SYSCALL_SLOTS] {
    let mut map = [EXECUTION_SYSCALL_NONE; EXECUTION_SYSCALL_SLOTS];
    // SAFETY: Box64 在首次 `Run` 前已完成环境与 Wine 标志初始化。
    let disabled = unsafe {
        ffi::env_log() >= ffi::box64::LOG_DEBUG as libc::c_int
            || ffi::env_rolling_log() != 0
            || ffi::wine() != 0
    };
    if disabled {
        return map;
    }
    for &(x64_nr, a64_nr) in DIRECT_SYSCALLS {
        map[x64_nr] = ExecutionConfig::encode_syscall(a64_nr as u16);
    }
    map
}
