//! 只承载 systrap 文件映射请求所需的 SCM_RIGHTS；每条消息恰好一个 FD。

use core::{
    ffi::c_void,
    mem::{align_of, size_of},
};

use crate::{cbinding::ndk_sockets as abi, sys::raw_syscall};

#[repr(align(8))]
struct Control([u8; 32]);

const _: () = {
    assert!(size_of::<abi::cmsghdr>() == 16);
    assert!(size_of::<abi::iovec>() == 16);
    assert!(align_of::<abi::cmsghdr>() <= 8);
};

pub fn check_same_uid(socket: i32) -> bool {
    if socket < 0 {
        return false;
    }
    let mut credentials: abi::ucred = unsafe { core::mem::zeroed() };
    let mut length = size_of::<abi::ucred>() as libc::socklen_t;
    if unsafe {
        abi::getsockopt(
            socket,
            abi::SOL_SOCKET as i32,
            abi::SO_PEERCRED as i32,
            (&mut credentials as *mut abi::ucred).cast::<c_void>(),
            &mut length,
        )
    } != 0
    {
        return false;
    }
    length as usize == size_of::<abi::ucred>() && credentials.uid == unsafe { libc::getuid() }
}

fn close_fd(fd: i32) {
    if fd >= 0 {
        let _ = raw_syscall(libc::SYS_close as u64, [fd as u64, 0, 0, 0, 0, 0]);
    }
}

fn align8(value: usize) -> usize {
    (value + 7) & !7
}

/// 收一个完整的 SOCK_SEQPACKET 消息，取其中唯一的 FD。
/// 返回值由调用者关闭；即使对端传来多个 FD，也会全部关闭后报错。
pub fn recv_one_fd(socket: i32) -> Result<i32, i32> {
    if socket < 0 {
        return Err(libc::EBADF);
    }
    let mut byte = 0u8;
    let mut iov = abi::iovec {
        iov_base: (&mut byte as *mut u8).cast::<c_void>(),
        iov_len: 1,
    };
    let mut control = Control([0; 32]);
    let mut msg: abi::msghdr = unsafe { core::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr().cast();
    msg.msg_controllen = control.0.len() as _;
    let n = raw_syscall(
        libc::SYS_recvmsg as u64,
        [
            socket as u64,
            (&mut msg as *mut abi::msghdr) as u64,
            abi::MSG_CMSG_CLOEXEC as u64,
            0,
            0,
            0,
        ],
    );
    if n < 0 {
        return Err((-n) as i32);
    }
    if n == 0 {
        return Err(libc::ECONNRESET);
    }
    let used = msg.msg_controllen as usize;
    if used > control.0.len() {
        return Err(libc::EPROTO);
    }
    let mut offset = 0usize;
    let mut received = [-1i32; 4];
    let mut count = 0usize;
    let mut valid_shape = true;
    while offset + size_of::<abi::cmsghdr>() <= used {
        let header = unsafe { &*control.0.as_ptr().add(offset).cast::<abi::cmsghdr>() };
        let length = header.cmsg_len as usize;
        let data_at = align8(size_of::<abi::cmsghdr>());
        if length < data_at || length > used - offset {
            valid_shape = false;
            break;
        }
        if header.cmsg_level == abi::SOL_SOCKET as i32 && header.cmsg_type == abi::SCM_RIGHTS as i32
        {
            if (length - data_at) % size_of::<i32>() != 0 {
                valid_shape = false;
                break;
            }
            let fds = (length - data_at) / size_of::<i32>();
            for i in 0..fds {
                let fd = unsafe {
                    control
                        .0
                        .as_ptr()
                        .add(offset + data_at + i * 4)
                        .cast::<i32>()
                        .read_unaligned()
                };
                if count < received.len() {
                    received[count] = fd;
                }
                count += 1;
            }
        } else {
            valid_shape = false;
        }
        offset += align8(length);
    }
    if !valid_shape
        || n != 1
        || byte != 1
        || count != 1
        || offset != used
        || msg.msg_flags & abi::MSG_CTRUNC as i32 != 0
    {
        for fd in received {
            close_fd(fd);
        }
        return Err(libc::EPROTO);
    }
    Ok(received[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_rights_message() {
        let mut sockets = [-1i32; 2];
        assert_eq!(
            raw_syscall(
                libc::SYS_socketpair as u64,
                [
                    libc::AF_UNIX as u64,
                    (libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC) as u64,
                    0,
                    sockets.as_mut_ptr() as u64,
                    0,
                    0,
                ]
            ),
            0
        );
        assert!(check_same_uid(sockets[0]));
        assert!(check_same_uid(sockets[1]));
        let name = b"rosetta-fd-probe\0";
        let source = raw_syscall(
            libc::SYS_memfd_create as u64,
            [name.as_ptr() as u64, libc::MFD_CLOEXEC as u64, 0, 0, 0, 0],
        );
        assert!(source >= 0);
        let content = b"x";
        assert_eq!(
            raw_syscall(
                libc::SYS_write as u64,
                [source as u64, content.as_ptr() as u64, 1, 0, 0, 0,]
            ),
            1
        );

        let mut byte = 1u8;
        let mut iov = abi::iovec {
            iov_base: (&mut byte as *mut u8).cast(),
            iov_len: 1,
        };
        let mut control = Control([0; 32]);
        let header = unsafe { &mut *control.0.as_mut_ptr().cast::<abi::cmsghdr>() };
        header.cmsg_len = (size_of::<abi::cmsghdr>() + size_of::<i32>()) as _;
        header.cmsg_level = abi::SOL_SOCKET as i32;
        header.cmsg_type = abi::SCM_RIGHTS as i32;
        unsafe {
            control
                .0
                .as_mut_ptr()
                .add(16)
                .cast::<i32>()
                .write(source as i32)
        };
        let mut msg: abi::msghdr = unsafe { core::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = 24;
        assert_eq!(
            raw_syscall(
                libc::SYS_sendmsg as u64,
                [
                    sockets[0] as u64,
                    (&msg as *const abi::msghdr) as u64,
                    0,
                    0,
                    0,
                    0,
                ]
            ),
            1
        );

        let received = recv_one_fd(sockets[1]).unwrap();
        let mut actual = [0u8; 1];
        assert_eq!(
            raw_syscall(
                libc::SYS_pread64 as u64,
                [received as u64, actual.as_mut_ptr() as u64, 1, 0, 0, 0,]
            ),
            1
        );
        assert_eq!(actual, *content);
        assert_eq!(
            raw_syscall(
                libc::SYS_fcntl as u64,
                [received as u64, libc::F_GETFD as u64, 0, 0, 0, 0,]
            ) & libc::FD_CLOEXEC as i64,
            libc::FD_CLOEXEC as i64
        );
        close_fd(received);
        close_fd(source as i32);
        close_fd(sockets[0]);
        close_fd(sockets[1]);
    }
}
