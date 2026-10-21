use super::*;

impl Call {
    pub fn denied_paths() {
        let process = Self::process();
        let tid = Self::tid();
        for (name, number, args) in [
            ("execve", libc::SYS_execve, [0; 6]),
            (
                "execveat",
                libc::SYS_execveat,
                [libc::AT_FDCWD as u64, 0, 0, 0, 0, 0],
            ),
            // CLONE_SIGHAND 必须配 CLONE_VM，此组合在无过滤时也应失败。
            (
                "clone",
                libc::SYS_clone,
                [(libc::CLONE_SIGHAND | libc::SIGCHLD) as u64, 0, 0, 0, 0, 0],
            ),
            ("clone3", libc::SYS_clone3, [0; 6]),
            ("ptrace", libc::SYS_ptrace, [u64::MAX, 0, 0, 0, 0, 0]),
            (
                "process_vm_writev",
                libc::SYS_process_vm_writev,
                [process, 0, 0, 0, 0, 0],
            ),
            ("kill", libc::SYS_kill, [process, 0, 0, 0, 0, 0]),
            ("tkill", libc::SYS_tkill, [tid, 0, 0, 0, 0, 0]),
        ] {
            let result = Self::invoke(number, args);
            if matches!(number, libc::SYS_clone | libc::SYS_clone3) && result.value >= 0 {
                if result.value == 0 {
                    // 若拒绝策略失效意外出生了子进程，不跑Rust析构/分配或继续测试。
                    unsafe { libc::_exit(0) }
                }
                let mut status = 0;
                loop {
                    let waited =
                        unsafe { libc::waitpid(result.value as i32, &mut status, libc::__WALL) };
                    if waited == result.value as i32 {
                        break;
                    }
                    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EINTR));
                }
            }
            assert_eq!(
                result,
                Self {
                    value: -1,
                    errno: libc::EPERM
                },
                "{name}"
            );
            eprintln!("thread-filter denied {name}: {result:?}");
        }
    }
}
