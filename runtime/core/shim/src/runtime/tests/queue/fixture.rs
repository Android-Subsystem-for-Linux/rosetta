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

    pub fn queue(&self) -> io::Result<Queue> {
        // 所有视图/原生线程均在 Fixture 前销毁；没有并行更改协议映射。
        unsafe {
            Queue::new(
                &mut self.space.lock().unwrap(),
                Q_LOGICAL,
                CTX_LOGICAL,
                &self.resource,
                100_000,
            )
        }
    }

    pub fn thread<'q>(&self, queue: &'q Queue, id: u32) -> io::Result<QueueThread<'q>> {
        unsafe {
            QueueThread::new(
                queue,
                &mut self.space.lock().unwrap(),
                Self::msg(id),
                id,
                &self.resource,
            )
        }
    }

    pub fn msg(id: u32) -> u64 {
        STUB + MSG_OFFSET + u64::from(id) * PAGE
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

    pub fn initialize_message(&self, address: u64, id: u32) -> u64 {
        let host = self
            .space
            .lock()
            .unwrap()
            .host_address(address, MSG_SIZE as u64)
            .unwrap();
        unsafe {
            (host as *mut u8).write_bytes(0, MSG_SIZE);
            ((host + MSG_SELF_OFFSET as u64) as *mut u64).write_volatile(address);
            ((host + MSG_THREAD_ID_OFFSET as u64) as *mut u32).write_volatile(id);
            (&*((host + MSG_STATE_OFFSET as u64) as *const AtomicU32))
                .store(SYSMSG__THREAD_STATE_INITIALIZING, Ordering::Release);
        }
        host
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
