use super::transport::Transport;
use prost::Message;
use rustix::net::SendFlags;
use shim::bootstrap::{Bootstrap, FilesUpdate};
use shim::runtime::files::Update;
use shim::runtime::hosted::Executor;
use shim::runtime::pressure::{PressureSink, Snapshot};
use std::{
    io,
    os::fd::{FromRawFd, IntoRawFd, OwnedFd},
    sync::Arc,
};

struct PacketPressureSink(OwnedFd);

impl PressureSink for PacketPressureSink {
    fn on_snapshot(&self, snapshot: Snapshot, reserve: u32) -> io::Result<()> {
        let mut frame = [0u8; 12];
        frame[0..4].copy_from_slice(&snapshot.soft_limit.to_le_bytes());
        frame[4..8].copy_from_slice(&snapshot.open_count.to_le_bytes());
        frame[8..12].copy_from_slice(&reserve.to_le_bytes());
        let sent = rustix::net::send(&self.0, &frame, SendFlags::NOSIGNAL)?;
        if sent != frame.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short hosted pressure packet",
            ));
        }
        Ok(())
    }
}

pub(super) fn run() -> io::Result<()> {
    if std::env::args().nth(1).is_some() {
        return Err(io::Error::other("unexpected peer argument"));
    }
    // 仅此测试进程约定 ExtraFiles 为 memory(3)/kill(4)/rpc(5)/pressure(6) 四个已交付 FD。
    // SAFETY: 测试驱动按固定顺序通过 ExtraFiles 移交四个独立打开的 FD 唯一所有权。
    let memory = unsafe { OwnedFd::from_raw_fd(3) };
    // SAFETY: 同上。
    let kill = unsafe { OwnedFd::from_raw_fd(4) };
    // SAFETY: 同上。
    let transport = Transport(unsafe { OwnedFd::from_raw_fd(5) });
    // SAFETY: 同上。
    let pressure = unsafe { OwnedFd::from_raw_fd(6) };

    // ExtraFiles 为跨 exec 交付而清除 CLOEXEC；接收后恢复正常 FD 契约。
    for fd in [&memory, &kill, &transport.0, &pressure] {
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
    let sink: Arc<dyn PressureSink> = Arc::new(PacketPressureSink(pressure));
    let executor = match Executor::new(
        &config,
        memory.into_raw_fd(),
        kill.into_raw_fd(),
        sink,
        None,
    ) {
        Ok(executor) => executor,
        Err(error) => {
            transport.reply(Err(io::Error::other(error)))?;
            return Ok(());
        }
    };
    transport.reply(Ok(executor.ready()))?;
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
        2 => {
            if payload.len() != 4 || !fds.is_empty() {
                return Err(io::Error::other("invalid StartThread arguments"));
            }
            let id = u32::from_le_bytes(payload.try_into().expect("u32"));
            executor
                .start_thread(id)
                .map(|()| Vec::new())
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
        _ => Err(io::Error::other(format!(
            "unknown hosted test operation {op}"
        ))),
    }
}
