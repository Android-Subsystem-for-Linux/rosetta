use super::*;
use std::sync::Mutex;

pub(super) struct Fixture {
    pub space: Mutex<AddressSpace>,
    pub resource: Arc<FileResource>,
    pub peer: Peer,
}

impl Fixture {
    pub fn new() -> Self {
        let file =
            rustix::fs::memfd_create(c"shim-queue-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&file, TOTAL).unwrap();
        let table = Arc::new(Table::seeded(10, 1, Arc::new(file)).unwrap());
        let resource = table.get(10).unwrap();
        let mut space = AddressSpace::new(TOTAL as usize, STUB..STUB + TOTAL, table).unwrap();
        // 同一唯一 AddressSpace 持有 Sentry RW 别名和 executor 的高位投影。
        for address in [0, STUB] {
            unsafe {
                space.map([
                    address,
                    TOTAL,
                    (libc::PROT_READ | libc::PROT_WRITE) as u64,
                    (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                    10,
                    0,
                ])
            }
            .unwrap();
        }
        let peer = Peer::at(space.host_address(0, TOTAL).unwrap());
        peer.initialize();
        Self {
            space: Mutex::new(space),
            resource,
            peer,
        }
    }

    pub fn queue(&self) -> io::Result<DispatchQueue> {
        self.queue_with_sleep(100_000)
    }

    pub fn queue_with_sleep(&self, deep_sleep: u64) -> io::Result<DispatchQueue> {
        // 所有视图/原生线程均在 Fixture 前销毁；没有并行更改协议映射。
        unsafe {
            DispatchQueue::new(
                &mut self.space.lock().unwrap(),
                Q_LOGICAL,
                CTX_LOGICAL,
                &self.resource,
                deep_sleep,
            )
        }
    }

    pub fn thread<'q>(&self, queue: &'q DispatchQueue, id: u32) -> ProtocolThread<'q> {
        ProtocolThread::new(queue, id)
    }

    pub fn remap(&mut self, start: u64, length: u64, offset: u64, protection: i32, flags: i32) {
        unsafe {
            self.space.get_mut().unwrap().map([
                start,
                length,
                protection as u64,
                (flags | libc::MAP_FIXED) as u64,
                10,
                offset,
            ])
        }
        .unwrap();
    }

    pub fn invalid<T>(result: io::Result<T>) {
        assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::EINVAL));
    }

    pub fn frame(seed: u64) -> Frame {
        let mut frame = Frame::new(Isa::A64);
        frame.gpr = std::array::from_fn(|n| seed.wrapping_add(n as u64 * 0x101_0307));
        frame.sp = seed ^ 0x5d39_1ae0;
        frame.pc = seed ^ 0x81c4_7000;
        frame.flags = seed ^ 0x17a3_804b_692e_00d0;
        frame.tls[0] = seed ^ 0x1357_2468;
        frame.q = std::array::from_fn(|n| std::array::from_fn(|i| (n * 11 + i) as u8 ^ seed as u8));
        frame.fpsr = 0x8040_0001;
        frame.fpcr = 0x0040_2000;
        frame
    }

    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::queue::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }
}
