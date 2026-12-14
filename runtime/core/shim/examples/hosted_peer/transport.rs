use rustix::{
    io::IoSliceMut,
    net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendFlags},
};
use std::{io, mem::MaybeUninit, os::fd::OwnedFd};

/// 测试 Binder 接缝的 packet socket；承载引导、线程控制与 FilesUpdated（最多 64 FD）。
pub(super) struct Transport(pub OwnedFd);

impl Transport {
    pub fn receive(&self) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
        let mut bytes = vec![0u8; 65536];
        let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(64))];
        let mut ancillary = RecvAncillaryBuffer::new(&mut control);
        let message = rustix::net::recvmsg(
            &self.0,
            &mut [IoSliceMut::new(&mut bytes)],
            &mut ancillary,
            RecvFlags::CMSG_CLOEXEC,
        )?;
        let mut fds = Vec::new();
        for message in ancillary.drain() {
            if let RecvAncillaryMessage::ScmRights(rights) = message {
                fds.extend(rights);
            }
        }
        if message
            .flags
            .intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated hosted control packet",
            ));
        }
        if message.bytes == 0 {
            return Ok(None);
        }
        bytes.truncate(message.bytes);
        Ok(Some((bytes, fds)))
    }

    pub fn reply(&self, result: io::Result<Vec<u8>>) -> io::Result<()> {
        let bytes = match result {
            Ok(body) => [vec![0], body].concat(),
            Err(error) => {
                eprintln!("hosted_peer RPC: {error}");
                [vec![1], error.to_string().into_bytes()].concat()
            }
        };
        let sent = rustix::net::send(&self.0, &bytes, SendFlags::NOSIGNAL)?;
        if sent != bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short hosted control packet",
            ));
        }
        Ok(())
    }
}
