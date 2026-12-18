use super::transport::Transport;
use prost::Message;
use shim::bootstrap::{Bootstrap, FilesUpdate};
use shim::runtime::files::Update;
use shim::runtime::hosted::{Attached, Executor};
use std::{
    io,
    os::fd::{AsFd, FromRawFd, IntoRawFd, OwnedFd},
};

pub(super) fn run() -> io::Result<()> {
    if std::env::args().nth(1).is_some() {
        return Err(io::Error::other("unexpected peer argument"));
    }
    // 仅此测试进程约定 ExtraFiles 为 memory(3)/kill(4)/rpc(5) 三个已交付 FD。
    // SAFETY: 测试驱动按固定顺序通过 ExtraFiles 移交三个独立打开的 FD 唯一所有权。
    let memory = unsafe { OwnedFd::from_raw_fd(3) };
    // SAFETY: 同上。
    let kill = unsafe { OwnedFd::from_raw_fd(4) };
    // SAFETY: 同上。
    let transport = Transport(unsafe { OwnedFd::from_raw_fd(5) });

    // ExtraFiles 为跨 exec 交付而清除 CLOEXEC；接收后恢复正常 FD 契约。
    for fd in [&memory, &kill, &transport.0] {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    }

    let (config, fds) = transport
        .receive()?
        .ok_or_else(|| io::Error::other("missing Bootstrap"))?;
    if !fds.is_empty() {
        return Err(io::Error::other(
            "Bootstrap uses the inherited memory and kill FDs",
        ));
    }
    eprintln!(
        "hosted Bootstrap: {:?}",
        Bootstrap::decode(config.as_slice())
    );
    let cache_dir = std::env::var("SHIM_CACHE_DIR").ok();
    let Attached {
        executor,
        proc_fd_dir,
        proc_limits_file,
    } = match Executor::open(&config, memory.into_raw_fd(), kill.into_raw_fd(), cache_dir) {
        Ok(attached) => attached,
        Err(error) => {
            transport.reply(Err(io::Error::other(error)))?;
            return Ok(());
        }
    };
    transport.reply_with_fds(
        Ok(executor.ready()),
        &[proc_fd_dir.as_fd(), proc_limits_file.as_fd()],
    )?;
    // 移交后立即关闭执行端本地副本，避免常驻占用。
    drop(proc_fd_dir);
    drop(proc_limits_file);
    while let Some((bytes, mut fds)) = transport.receive()? {
        let result = dispatch(&executor, &bytes, &mut fds);
        transport.reply(result)?;
    }
    executor.close()
}

fn dispatch(executor: &Executor, bytes: &[u8], fds: &mut Vec<OwnedFd>) -> io::Result<Vec<u8>> {
    let (&op, payload) = bytes
        .split_first()
        .ok_or_else(|| io::Error::other("empty hosted test operation"))?;
    match op {
        1 => {
            if payload.len() != 4 || fds.len() != 1 {
                return Err(io::Error::other("invalid CreateThread arguments"));
            }
            let id = u32::from_le_bytes(payload.try_into().expect("u32"));
            let interrupt = fds.pop().expect("one FD").into_raw_fd();
            executor
                .create_thread(id, interrupt)
                .map(|tid| tid.to_le_bytes().to_vec())
                .map_err(io::Error::other)
        }
        3 => {
            let decoded = FilesUpdate::decode(payload).map_err(io::Error::other)?;
            let batch = Update {
                base_revision: decoded.base_revision,
                revision: decoded.revision,
                descriptors: decoded
                    .descriptors
                    .into_iter()
                    .map(|d| (d.id, d.fd_index, d.kind))
                    .collect(),
                upsert: decoded
                    .upsert
                    .into_iter()
                    .map(|b| (b.source_fd, b.descriptor_id))
                    .collect(),
                removed: decoded.removed,
                retired: decoded.retired,
                files: std::mem::take(fds),
            };
            executor
                .files_updated(batch)
                .map(|rev| rev.to_le_bytes().to_vec())
                .map_err(io::Error::other)
        }
        4 => {
            if !fds.is_empty() {
                return Err(io::Error::other("SetProcessName takes no FDs"));
            }
            executor
                .set_process_name(payload)
                .map(|()| Vec::new())
                .map_err(io::Error::other)
        }
        5 => {
            if payload.len() != 4 || !fds.is_empty() {
                return Err(io::Error::other("invalid SetProcessPriority arguments"));
            }
            let nice = i32::from_le_bytes(payload.try_into().expect("i32"));
            executor
                .set_process_priority(nice)
                .map(|()| Vec::new())
                .map_err(io::Error::other)
        }
        _ => Err(io::Error::other(format!(
            "unknown hosted test operation {op}"
        ))),
    }
}
