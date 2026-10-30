//! 内核保留原始身份的信号 pipe；绑定与读取不经过裸 TID 控制入口。
use rustix::{
    fs::{FileType, OFlags},
    io::{Errno, FdFlags},
};
use std::{
    io,
    marker::PhantomData,
    os::fd::{AsRawFd, OwnedFd},
    rc::Rc,
};

#[cfg(target_os = "linux")]
use linux_raw_sys::general as uapi;
#[cfg(target_os = "android")]
use ndk_sys as uapi;

/// 一次有界读取的结果，不把 EOF、没有通知或 EINTR 混成成功消费。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum Drain {
    Read(usize),
    Empty,
    Closed,
    Interrupted,
    Error(Errno),
}

/// 必须在接收信号的原生线程中创建；不能转移给其他线程读取或销毁。
pub(in crate::runtime) struct ThreadReceiver {
    fd: OwnedFd,
    capacity: usize,
    _thread: PhantomData<Rc<()>>,
}

impl ThreadReceiver {
    /// 接管只读、NONBLOCK、CLOEXEC 的 FIFO，绑定当前线程的 SIGCHLD。
    /// 调用方从构造前至 Slot 发布后保持 SIGCHLD 屏蔽，并在解除屏蔽前
    /// 调用 drain 检查绑定前的通知；O_ASYNC 不补发已经发生的事件。
    /// 活期不得改变共享 open-file-description 的 owner、flags 或容量。
    pub fn bind(fd: OwnedFd) -> io::Result<Self> {
        let (flags, capacity) = Recipient::validate(&fd)?;
        Recipient::Thread.bind(&fd, flags)?;
        Ok(Self {
            fd,
            capacity,
            _thread: PhantomData,
        })
    }

    /// 只接本进程 private factory 创建的 socketpair 端，不扩展外部 FIFO 契约。
    /// 与 pipe 一样在目标线程内 arm；socket 不使用 F_GETPIPE_SZ。
    pub(super) fn bind_local(fd: OwnedFd) -> io::Result<Self> {
        let flags = rustix::fs::fcntl_getfl(&fd)?;
        Recipient::Thread.bind(&fd, flags)?;
        Ok(Self {
            fd,
            capacity: 4096,
            _thread: PhantomData,
        })
    }

    /// 注销前停止生成新的FASYNC通知；FD仍存活，已排队通知仍由原Slot消费。
    pub(super) fn disarm(&self) -> io::Result<()> {
        let flags = rustix::fs::fcntl_getfl(&self.fd)?;
        rustix::fs::fcntl_setfl(&self.fd, flags & !OFlags::ASYNC)?;
        Ok(())
    }

    /// 只做一次 min(capacity, 4096) 大小的 nonblocking read，消费一批通知，
    /// 不保证排空；大于 4096 字节或 packet pipe 可能剩余。持续 producer
    /// 不能延长本次 handler，每次调用独立栈 buffer，允许同线程信号重入。
    /// EINTR 不丢失数据，返回 Interrupted 交调用方保留 pending/决定重试；
    /// 不在 handler 里无界重试。外层负责保存和恢复 errno。
    ///
    /// 读到字节仅表示 notice；调用方先 ack 本地 pending，再检查当前
    /// Context.Interrupt，不用本方法的返回值伪造 Context 完成。销毁前
    /// 仍须屏蔽 SIGCHLD 并清除所有 Slot 指针，不能让 handler 访问已关 FD。
    pub fn drain(&self) -> Drain {
        let mut buffer = [0u8; 4096];
        let length = self.capacity.min(buffer.len());
        match rustix::io::read(&self.fd, &mut buffer[..length]) {
            Ok(0) => Drain::Closed,
            Ok(count) => Drain::Read(count),
            Err(Errno::AGAIN) => Drain::Empty,
            Err(Errno::INTR) => Drain::Interrupted,
            Err(error) => Drain::Error(error),
        }
    }
}

/// 绑定进程身份，不能在线程 join 后就丢弃；附着对象持有至进程真退役。
/// 它不依赖创建线程的生命周期，可以移交给同进程的控制者持有。
pub struct KillReceiver {
    _fd: OwnedFd,
}

impl KillReceiver {
    /// 接管强制终止读端，绑定当前进程的 SIGKILL。
    ///
    /// 已有字节或 EOF 表示终止已请求，会立即终止当前进程；不得在测试
    /// 主进程中构造此类负例。先绑定再检查，封住 writer 在绑定前关闭而
    /// O_ASYNC 不补发通知的窗口。调用方不得另留该 reader 的活跃别名。
    pub fn bind(fd: OwnedFd) -> io::Result<Self> {
        let (flags, _) = Recipient::validate(&fd)?;
        Recipient::Process.bind(&fd, flags)?;
        let mut byte = [0u8; 1];
        match rustix::io::read(&fd, &mut byte) {
            Err(Errno::AGAIN) => Ok(Self { _fd: fd }),
            Err(error) => Err(error.into()),
            Ok(_) => {
                // 当前进程仍在本构造函数执行，不能在调用之间变成另一个
                // 同数字 PID 的进程；不接受外部保存的 PID/TID。
                rustix::process::kill_process(
                    rustix::process::getpid(),
                    rustix::process::Signal::KILL,
                )?;
                // SIGKILL 不可屏蔽，正常内核不会返回用户态到这里；即使
                // 调用被外部 interpose，也绝不把待终止实例发布为可用。
                Err(io::Error::from_raw_os_error(libc::ECANCELED))
            }
        }
    }
}

/// 对应真实 fcntl owner 的两个用途，不接受外部 PID/TID 数字。
enum Recipient {
    Thread,
    Process,
}

impl Recipient {
    fn validate(fd: &OwnedFd) -> io::Result<(OFlags, usize)> {
        let flags = rustix::fs::fcntl_getfl(fd)?;
        let descriptor = rustix::io::fcntl_getfd(fd)?;
        let stat = rustix::fs::fstat(fd)?;
        if flags & OFlags::ACCMODE != OFlags::RDONLY
            || !flags.contains(OFlags::NONBLOCK)
            || !descriptor.contains(FdFlags::CLOEXEC)
            || FileType::from_raw_mode(stat.st_mode) != FileType::Fifo
        {
            log::error!(
                "invalid signal pipe: flags={flags:?}, descriptor={descriptor:?}, mode={:#o}",
                stat.st_mode
            );
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let capacity = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPIPE_SZ) };
        if capacity < 0 {
            return Err(io::Error::last_os_error());
        }
        if capacity == 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        Ok((flags, capacity as usize))
    }

    fn bind(self, fd: &OwnedFd, flags: OFlags) -> io::Result<()> {
        let (kind, pid, signal) = match self {
            Self::Thread => (uapi::F_OWNER_TID, rustix::thread::gettid(), libc::SIGCHLD),
            Self::Process => (uapi::F_OWNER_PID, rustix::process::getpid(), libc::SIGKILL),
        };
        // 声明来自现有 NDK/Linux UAPI；不复制 struct f_owner_ex。
        let owner = uapi::f_owner_ex {
            type_: kind as i32,
            pid: pid.as_raw_pid(),
        };
        if unsafe { libc::fcntl(fd.as_raw_fd(), uapi::F_SETOWN_EX as i32, &owner) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd.as_raw_fd(), uapi::F_SETSIG as i32, signal) } < 0 {
            return Err(io::Error::last_os_error());
        }
        rustix::fs::fcntl_setfl(fd, flags | OFlags::ASYNC)?;
        // Linux socket fasync 可能忽略底层注册分配失败并返回成功；真正
        // 插入通知链以后才置 ASYNC。发布可唤醒身份前必须确认实际 flags。
        let actual = rustix::fs::fcntl_getfl(fd)?;
        if !actual.contains(OFlags::ASYNC | OFlags::NONBLOCK) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        Ok(())
    }
}
