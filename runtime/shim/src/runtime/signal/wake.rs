//! 进程内的线程唤醒端；内核保存接收 task 身份，不发送到缓存的数字 TID。
use std::{
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

/// 只交给控制端持有，接收端仅由目标原生线程的 Registration 拥有。
/// 最后关闭会使接收端观察到 EOF；它是控制来源失败，不是 guest 中断。
pub struct Wake {
    fd: OwnedFd,
}

impl Wake {
    pub(super) fn pair() -> io::Result<(Self, OwnedFd)> {
        use rustix::net::{AddressFamily, SocketFlags, SocketType};
        let (reader, writer) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            None,
        )?;
        Ok((Self { fd: writer }, reader))
    }

    /// 发送一次通知。调用方先发布真实 stop/pause 条件，通知不携带命令。
    /// EINTR/EAGAIN/EPIPE 保留原 errno；接收端带着未读通知关闭后，下一次发送
    /// 先得到 ECONNRESET，之后才是 EPIPE。发送成功也不是已暂停或已退出证明。
    /// 关闭编排须重复通知并唤醒其它等待点，直到线程真实退出后再 join。
    ///
    /// NOSIGNAL 避免接收端已退出时反向触发 SIGPIPE。DONTWAIT 只排除
    /// socket 缓冲等待，不能保证内核分配或 Unix GC 的绝对最长延迟。
    /// 此方法只在普通控制线程调用，不在 handler 或每次 guest 入场调用。
    pub fn notify(&self) -> io::Result<()> {
        Self::notify_descriptor(self.fd.as_fd())
    }

    pub(in crate::runtime) fn notify_descriptor(fd: BorrowedFd<'_>) -> io::Result<()> {
        let flags = rustix::net::SendFlags::DONTWAIT | rustix::net::SendFlags::NOSIGNAL;
        match rustix::net::send(fd, &[1], flags)? {
            1 => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "empty control notification",
            )),
        }
    }
}

impl AsFd for Wake {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}
