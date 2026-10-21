use super::*;
use linux_raw_sys::ptrace::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W};

#[test]
fn binding_preserves_the_errno_actually_returned_by_the_kernel() {
    let name = "errors::binding_preserves_the_errno_actually_returned_by_the_kernel";
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let pipe = Pipe::ordinary();
    reject(libc::SYS_fcntl, 1, uapi::F_SETOWN_EX, libc::EIO);
    let error = ThreadReceiver::bind(pipe.read).err().unwrap();
    assert_eq!(error.raw_os_error(), Some(libc::EIO));
    println!("real kernel SECCOMP_RET_ERRNO(fcntl F_SETOWN_EX)=EIO was preserved");
    Fixture::complete();
}

#[test]
fn interrupted_read_remains_distinct_from_eagain_and_eof() {
    read_error(
        "errors::interrupted_read_remains_distinct_from_eagain_and_eof",
        libc::EINTR,
    );
}

#[test]
fn drain_preserves_an_actual_read_error() {
    read_error("errors::drain_preserves_an_actual_read_error", libc::EIO);
}

fn read_error(name: &str, error: i32) {
    if Fixture::child(name, Action::None, Expected::Complete) {
        return;
    }
    let _mask = Mask::block();
    let pipe = Pipe::ordinary();
    let raw = pipe.read.as_raw_fd();
    let receiver = ThreadReceiver::bind(pipe.read).unwrap();
    Pipe::write(&pipe.write, &[1]);
    reject(libc::SYS_read, 0, raw as u32, error);
    let expected = if error == libc::EINTR {
        Drain::Interrupted
    } else {
        Drain::Error(rustix::io::Errno::from_raw_os_error(error))
    };
    assert_eq!(receiver.drain(), expected);
    println!("real kernel SECCOMP_RET_ERRNO(read fd={raw})={error}: {expected:?}");
    Fixture::complete();
}

/// 只给当前隔离 child 线程的单一 syscall/参数定向注入内核 errno。
/// 它不解释或复刻生产 filter，也不把模拟 libc 返回当内核证据。
fn reject(number: libc::c_long, argument: usize, value: u32, error: i32) {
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
        instruction(equal, 0, 3, number as u32),
        instruction(
            load,
            0,
            0,
            (std::mem::offset_of!(libc::seccomp_data, args) + argument * 8) as u32,
        ),
        instruction(equal, 0, 1, value),
        instruction(ret, 0, 0, libc::SECCOMP_RET_ERRNO | error as u32),
        instruction(ret, 0, 0, libc::SECCOMP_RET_ALLOW),
    ];
    let filter = libc::sock_fprog {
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
                &filter as *const libc::sock_fprog,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        },
        0,
        "{:?}",
        io::Error::last_os_error()
    );
}

const fn instruction(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}
