use super::*;
use linux_raw_sys::ptrace::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W};

pub(super) struct ReadFault;

impl ReadFault {
    /// 只拒绝本隔离child当前线程对这一reader的read；其他系统调用不变。
    /// 这是实际内核故障注入，不解释生产BPF，也不修改生产可见接口。
    pub fn install(reader: i32) {
        let instruction = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
        let load = (BPF_LD | BPF_W | BPF_ABS) as u16;
        let equal = (BPF_JMP | BPF_JEQ | BPF_K) as u16;
        let ret = (BPF_RET | BPF_K) as u16;
        let mut code = [
            instruction(
                load,
                0,
                0,
                std::mem::offset_of!(libc::seccomp_data, nr) as u32,
            ),
            instruction(equal, 0, 3, libc::SYS_read as u32),
            instruction(
                load,
                0,
                0,
                std::mem::offset_of!(libc::seccomp_data, args) as u32,
            ),
            instruction(equal, 0, 1, reader as u32),
            instruction(ret, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EIO as u32),
            instruction(ret, 0, 0, libc::SECCOMP_RET_ALLOW),
        ];
        let program = libc::sock_fprog {
            len: code.len() as u16,
            filter: code.as_mut_ptr(),
        };
        assert_eq!(
            unsafe {
                libc::prctl(
                    libc::PR_SET_NO_NEW_PRIVS,
                    1 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                    &program as *const libc::sock_fprog,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                )
            },
            0,
            "{:?}",
            io::Error::last_os_error()
        );
        let mut byte = 0u8;
        assert_eq!(
            unsafe { libc::read(reader, (&mut byte as *mut u8).cast(), 1) },
            -1
        );
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EIO));
    }
}
