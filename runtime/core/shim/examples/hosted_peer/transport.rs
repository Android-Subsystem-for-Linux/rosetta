use rustix::{
    io::{IoSlice, IoSliceMut},
    net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags,
    },
};
use std::{
    io,
    mem::MaybeUninit,
    os::fd::{BorrowedFd, OwnedFd},
};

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
        self.reply_with_fds(result, &[])
    }

    pub fn reply_with_fds(
        &self,
        result: io::Result<Vec<u8>>,
        fds: &[BorrowedFd<'_>],
    ) -> io::Result<()> {
        let (bytes, send_fds): (Vec<u8>, &[BorrowedFd<'_>]) = match result {
            Ok(body) => ([vec![0], body].concat(), fds),
            Err(error) => {
                eprintln!("hosted_peer RPC: {error}");
                ([vec![1], error.to_string().into_bytes()].concat(), &[])
            }
        };
        let sent = if send_fds.is_empty() {
            rustix::net::send(&self.0, &bytes, SendFlags::NOSIGNAL)?
        } else {
            let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
            let mut ancillary = SendAncillaryBuffer::new(&mut control);
            if !ancillary.push(SendAncillaryMessage::ScmRights(send_fds)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "too many reply FDs",
                ));
            }
            rustix::net::sendmsg(
                &self.0,
                &[IoSlice::new(&bytes)],
                &mut ancillary,
                SendFlags::NOSIGNAL,
            )?
        };
        if sent != bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short hosted control packet",
            ));
        }
        Ok(())
    }
}
