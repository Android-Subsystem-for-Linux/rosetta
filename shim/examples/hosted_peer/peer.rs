use super::transport::Transport;
use prost::Message;
use shim::bootstrap::Bootstrap;
use shim::runtime::hosted::Executor;
use std::{
    io,
    os::fd::{FromRawFd, IntoRawFd, OwnedFd},
};

pub(super) fn run() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let uid = args
        .next()
        .ok_or_else(|| io::Error::other("missing trusted UID"))?
        .parse()
        .map_err(|_| io::Error::other("invalid trusted UID"))?;
    let directory = args
        .next()
        .ok_or_else(|| io::Error::other("missing dataDir"))?;
    if args.next().is_some() {
        return Err(io::Error::other("unexpected peer argument"));
    }
    // 仅此测试进程约定 ExtraFiles 为 memfd/control/kill/RPC 四个已交付 FD。
    // 前三个交给 public Executor，最后一个只代替测试中的 Binder 调用。
    let transport = Transport(unsafe { OwnedFd::from_raw_fd(6) });
    let descriptors = [3, 4, 5].map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    // ExtraFiles 为跨 exec 交付而清除 CLOEXEC；接收后恢复正常 FD 契约。
    // Binder/SCM_RIGHTS 产品交付不需要这个测试适配步骤。
    for fd in &descriptors {
        eprintln!(
            "hosted inherited FD flags: {:?}",
            rustix::io::fcntl_getfd(fd)?
        );
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    }
    let (config, fds) = transport
        .receive()?
        .ok_or_else(|| io::Error::other("missing Bootstrap"))?;
    if !fds.is_empty() {
        return Err(io::Error::other("Bootstrap uses the three inherited FDs"));
    }
    eprintln!(
        "hosted Bootstrap: {:?}",
        Bootstrap::decode(config.as_slice())
    );
    let executor = match Executor::new(
        config,
        descriptors
            .into_iter()
            .map(IntoRawFd::into_raw_fd)
            .collect(),
        uid,
        directory,
    ) {
        Ok(executor) => executor,
        Err(error) => {
            transport.reply(Err(io::Error::other(error)))?;
            return Ok(());
        }
    };
    transport.reply(Ok(executor.ready()))?;
    while let Some((bytes, mut fds)) = transport.receive()? {
        let result = (|| {
            if bytes.len() != 5 {
                return Err(io::Error::other("expected Create/Start and one u32 ID"));
            }
            let id = u32::from_le_bytes(bytes[1..].try_into().expect("five-byte packet"));
            match (bytes[0], fds.len()) {
                (1, 1) => executor
                    .create_thread(id, fds.pop().expect("one FD").into_raw_fd())
                    .map(|tid| tid.to_le_bytes().to_vec())
                    .map_err(io::Error::other),
                (2, 0) => executor
                    .start_thread(id)
                    .map(|()| Vec::new())
                    .map_err(io::Error::other),
                _ => Err(io::Error::other(
                    "invalid hosted test operation or FD count",
                )),
            }
        })();
        transport.reply(result)?;
    }
    executor.close()
}
