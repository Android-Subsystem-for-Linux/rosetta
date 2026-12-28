use super::*;
use crate::runtime::{files::Table, memory::AddressSpace, protocol::MappingChannel};
use std::sync::Arc;

pub(super) struct Fixture {
    pub space: AddressSpace,
    pub peer: Peer,
}

impl Fixture {
    pub fn new() -> Self {
        let file = rustix::fs::memfd_create(c"shim-syscall-test", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        rustix::fs::ftruncate(&file, 4 * ALIGN).unwrap();
        let table = Arc::new(Table::seeded(10, 1, Arc::new(file)).unwrap());
        let mut space =
            AddressSpace::new(16 * ALIGN as usize, STUB..STUB + 4 * ALIGN, table).unwrap();
        // 同一 AddressSpace 里的 RW 低位别名扮演 Sentry；服务的 R/RW 高位投影由 Message 建立。
        unsafe {
            space.map([
                0,
                2 * ALIGN,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                10,
                0,
            ])
        }
        .unwrap();
        let peer = Peer::at(space.host_address(0, 2 * ALIGN).unwrap());
        peer.result().store(SENTINEL, Ordering::Relaxed);
        Self { space, peer }
    }

    pub fn message(&mut self) -> io::Result<MappingChannel> {
        // 每个成功构造的 view 都先于 self.space 释放；测试中不改协议页。
        unsafe { MappingChannel::new(&mut self.space, STUB, 10, 0) }
    }

    pub fn map(&mut self, address: u64, protection: i32, flags: i32, offset: u64) {
        unsafe {
            self.space.map([
                address,
                ALIGN,
                protection as u64,
                (flags | libc::MAP_FIXED) as u64,
                10,
                offset,
            ])
        }
        .unwrap();
    }

    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::syscall::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }
}
