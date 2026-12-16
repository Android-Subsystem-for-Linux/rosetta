//! 仅真实执行线程安装的附加拒绝策略；不替代 DBT/gVisor 的 guest syscall 处理。
use linux_raw_sys::ptrace::{
    AUDIT_ARCH_AARCH64, BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W,
    SECCOMP_FILTER_FLAG_SPEC_ALLOW, SECCOMP_SET_MODE_FILTER,
};
use std::io;

const DENIED: [libc::c_long; 8] = [
    libc::SYS_execve,
    libc::SYS_execveat,
    libc::SYS_clone,
    libc::SYS_clone3,
    libc::SYS_ptrace,
    libc::SYS_process_vm_writev,
    libc::SYS_kill,
    libc::SYS_tkill,
];
const SELF_SCOPED: [libc::c_long; 2] = [libc::SYS_process_vm_readv, libc::SYS_tgkill];
const PROGRAM_LEN: usize = 7 + DENIED.len() * 2 + SELF_SCOPED.len() * 5;
const _: () = assert!(PROGRAM_LEN <= u16::MAX as usize);

/// 当前 a64-exec 原生线程启动时调用一次；Ok 后才能发布可启动的 TID。
/// 不在可重复构造的 DBT 原语或每次 run 中调用，也不安装到 controller、
/// ART/Binder、cache 或 syscall 辅助线程。生命周期负责避免重复追加。
///
/// 不使用 TSYNC。未来子任务仍会继承内核策略，因此 helper 必须由未过滤
/// controller 创建；本策略拒绝当前线程的 clone。没有可卸载的 Drop。
/// 失败保留真实 errno；NO_NEW_PRIVS 可能已经不可逆地设置，调用者须退役
/// 此线程，不能发布 TID 或把失败当成无过滤运行。
pub fn install() -> io::Result<()> {
    // SAFETY: `getpid` 无内存安全前提，恒返回当前进程 PID。
    let mut instructions = program(unsafe { libc::getpid() } as u32);
    let filter = libc::sock_fprog {
        len: instructions.len() as u16,
        filter: instructions.as_mut_ptr(),
    };
    // SAFETY: `PR_SET_NO_NEW_PRIVS` 仅设置当前线程标志位，无指针解引用。
    if unsafe {
        libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            1 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // 返回 0 才证明本次内核接受过滤。Android 可能原本已有 mode2，
    // PR_GET_SECCOMP 不能辨认本策略，更不能据它跳过追加。
    // SAFETY: `filter` 指向栈上活的 `instructions` BPF 程序数组，长度与 `len` 一致。
    let installed = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_SPEC_ALLOW,
            &filter as *const libc::sock_fprog,
        )
    };
    if installed == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
        return Err(error);
    }
    // 当前支持的旧内核可能没有 syscall/flag；prctl 安装同一份程序，
    // 仍无 TSYNC。该路径不保留 SPEC_ALLOW 的推测执行策略，不能宣称同性能。
    // SAFETY: `filter` 指向有效的 BPF 程序描述符。
    if unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER as libc::c_ulong,
            &filter as *const libc::sock_fprog,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn program(process: u32) -> [libc::sock_filter; PROGRAM_LEN] {
    let load = BPF_LD | BPF_W | BPF_ABS;
    let equal = BPF_JMP | BPF_JEQ | BPF_K;
    let ret = BPF_RET | BPF_K;
    let allow = libc::SECCOMP_RET_ALLOW;
    let deny = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    let mut result = [instruction(ret, 0, 0, allow); PROGRAM_LEN];
    result[..6].copy_from_slice(&[
        instruction(
            load,
            0,
            0,
            std::mem::offset_of!(libc::seccomp_data, arch) as u32,
        ),
        instruction(equal, 1, 0, AUDIT_ARCH_AARCH64),
        instruction(ret, 0, 0, deny),
        instruction(
            load,
            0,
            0,
            std::mem::offset_of!(libc::seccomp_data, nr) as u32,
        ),
        instruction(equal, 0, 1, libc::SYS_futex as u32),
        instruction(ret, 0, 0, allow),
    ]);
    let mut next = 6;
    for syscall in DENIED {
        result[next..next + 2].copy_from_slice(&[
            instruction(equal, 0, 1, syscall as u32),
            instruction(ret, 0, 0, deny),
        ]);
        next += 2;
    }
    // Linux 将这两个参数作为 pid_t 消费，比较实际低32位；不解引用 iovec。
    for syscall in SELF_SCOPED {
        result[next..next + 5].copy_from_slice(&[
            instruction(equal, 0, 4, syscall as u32),
            instruction(
                load,
                0,
                0,
                std::mem::offset_of!(libc::seccomp_data, args) as u32,
            ),
            instruction(equal, 0, 1, process),
            instruction(ret, 0, 0, allow),
            instruction(ret, 0, 0, deny),
        ]);
        next += 5;
    }
    // 最后一条保持默认 ALLOW；现有宿主过滤仍可独立拒绝调用。
    result
}

const fn instruction(code: u32, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    }
}
