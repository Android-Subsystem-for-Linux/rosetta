use super::*;
use crate::runtime::{
    files::{FileResource, Table},
    memory::AddressSpace,
    syscall::Message,
};
use std::{
    process::{Command, Stdio},
    sync::Arc,
    time::Instant,
};

pub(super) struct Fixture {
    pub space: AddressSpace,
    pub resource: Arc<FileResource>,
    pub peer: Peer,
}

impl Fixture {
    pub fn new() -> Self {
        let file = rustix::fs::memfd_create(c"shim-syscall-test", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        rustix::fs::ftruncate(&file, 4 * PAGE).unwrap();
        let table = Arc::new(Table::seeded(10, 1, Arc::new(file)).unwrap());
        let resource = table.get(10).unwrap();
        let mut space =
            AddressSpace::new(16 * PAGE as usize, STUB..STUB + 4 * PAGE, table).unwrap();
        // 一份 AddressSpace 同时持有 Sentry 的 RW 低位别名和服务的 R/RW
        // 高位投影，不另造 Region owner，也不把 stub 标签加到 guest base。
        for (address, length, protection, offset) in [
            (0, 2 * PAGE, libc::PROT_READ | libc::PROT_WRITE, 0),
            (STUB, PAGE, libc::PROT_READ, 0),
            (STUB + PAGE, PAGE, libc::PROT_READ | libc::PROT_WRITE, PAGE),
        ] {
            unsafe {
                space.map([
                    address,
                    length,
                    protection as u64,
                    (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                    10,
                    offset,
                ])
            }
            .unwrap();
        }
        let peer = Peer::at(space.host_address(0, 2 * PAGE).unwrap());
        peer.result().store(SENTINEL, Ordering::Relaxed);
        Self {
            space,
            resource,
            peer,
        }
    }

    pub fn message(&mut self) -> io::Result<Message> {
        // 每个成功构造的 view 都先于 self.space 释放；测试中不改协议页。
        unsafe { Message::new(&mut self.space, STUB, &self.resource, 0) }
    }

    pub fn map(&mut self, address: u64, protection: i32, flags: i32, offset: u64) {
        unsafe {
            self.space.map([
                address,
                PAGE,
                protection as u64,
                (flags | libc::MAP_FIXED) as u64,
                10,
                offset,
            ])
        }
        .unwrap();
    }

    pub fn invalid(result: io::Result<Message>) {
        assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::EINVAL));
    }

    pub fn child(name: &str) -> bool {
        let marker = "SHIM_SYSCALL_CHILD";
        if std::env::var(marker).as_deref() == Ok(name) {
            return false;
        }
        let test = format!("runtime::tests::syscall::{name}");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--test-threads=1", "--nocapture"])
            .env(marker, name)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "syscall child deadline: {} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(2));
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(73),
            "{:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    pub fn complete() -> ! {
        // 自定义非零码排除 --exact 拼错而运行零测试的伪通过。
        unsafe { libc::_exit(73) }
    }
}
