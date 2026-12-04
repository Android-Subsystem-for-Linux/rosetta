use super::*;
use std::path::Path;

impl Fixture {
    pub fn start(&mut self) -> i32 {
        let slot =
            SYSTRAP_HOSTED_SYSMSG_STACK + SYSMSG__PER_THREAD_MEM_SIZE as u64 * u64::from(TID);
        let shared = slot + SYSMSG__PER_THREAD_SHARED_STACK_OFFSET as u64;
        let logical = self.config.message_address(TID).unwrap();
        let offset = STACK_FILE + SYSMSG__MSG_OFFSET_FROM_SHARED_STACK as u64;
        self.memory.fill(offset, MSG_SIZE, 0xcc);
        let (reader, writer) = Memory::pipe();
        let tid = self
            .executor
            .create_thread(TID, reader.into_raw_fd())
            .unwrap();
        self.interrupt = Some(writer);
        assert!(tid > 0 && tid != self.ready.syscall_tid && tid != self.ready.pid);
        let status = std::fs::read_to_string(format!("/proc/self/task/{tid}/status")).unwrap();
        assert!(status.lines().any(|line| line == "NoNewPrivs:\t1"));
        assert!(status.lines().any(|line| line == "Seccomp:\t2"));
        assert_eq!(self.memory.read::<[u8; MSG_SIZE]>(offset), [0xcc; MSG_SIZE]);
        // 复刻 Sentry 的真实准备顺序；在 Start 前，Msg 既未初始化也不可被读取。
        self.map(
            shared,
            SYSMSG__PER_THREAD_SHARED_STACK_SIZE as u64,
            libc::PROT_READ,
            3,
            STACK_FILE,
            false,
        );
        assert_eq!(self.memory.read::<[u8; MSG_SIZE]>(offset), [0xcc; MSG_SIZE]);
        self.map(
            shared,
            SYSMSG__PER_THREAD_SHARED_STACK_SIZE as u64,
            RW,
            3,
            STACK_FILE,
            false,
        );
        self.map(
            slot + SYSMSG__PER_THREAD_PRIVATE_STACK_OFFSET as u64,
            SYSMSG__PER_THREAD_PRIVATE_STACK_SIZE as u64,
            RW,
            0,
            0,
            true,
        );
        assert_eq!(self.memory.read::<[u8; MSG_SIZE]>(offset), [0xcc; MSG_SIZE]);
        self.memory.fill(offset, MSG_SIZE, 0);
        self.memory.write(offset + MSG_SELF_OFFSET as u64, logical);
        self.memory.write(offset + MSG_LINE_OFFSET as u64, -1i32);
        self.memory.write(offset + MSG_THREAD_ID_OFFSET as u64, TID);
        self.memory.write(
            offset + MSG_SYSHANDLER_STACK_OFFSET as u64,
            slot + SYSMSG__PER_THREAD_PRIVATE_STACK_OFFSET as u64
                + SYSMSG__PER_THREAD_PRIVATE_STACK_SIZE as u64,
        );
        self.memory
            .word(offset + MSG_STATE_OFFSET as u64)
            .store(SYSMSG__THREAD_STATE_INITIALIZING, Ordering::Release);
        self.executor.start_thread(TID).unwrap();
        tid
    }

    pub fn finish(self, native: Option<i32>) {
        self.executor.close().unwrap();
        // pthread_join 等 clear_child_tid 清零；Linux 随后才从 PID 表移除 task。
        // 真实 join 已完成，/proc 是独立的最终可见性观察，不能要求同一瞬间消失。
        let deadline = Instant::now() + Duration::from_secs(2);
        for tid in native.into_iter().chain([self.ready.syscall_tid]) {
            while Path::new(&format!("/proc/self/task/{tid}")).exists() {
                assert!(
                    Instant::now() < deadline,
                    "joined task remains visible: {tid}"
                );
                thread::yield_now();
            }
        }
        assert!(
            rustix::io::fcntl_getfd(&self.kill).is_ok(),
            "kill writer must survive close"
        );
        let Self {
            executor,
            client,
            memory,
            extra,
            interrupt,
            kill,
            ..
        } = self;
        drop(executor);
        let _ = zruntime::block_on(client.close());
        drop(interrupt);
        drop(kill);
        // 两个 Sentry alias/FD 继续存活；Executor 的全部同源映射及 FD 应已释放。
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
            let files = ["memfd:shim-hosted-memory", "memfd:shim-hosted-code"];
            let mapping_counts =
                files.map(|name| maps.lines().filter(|line| line.contains(name)).count());
            let descriptor_counts = files.map(Self::descriptors_named);
            if mapping_counts == [1, 1] && descriptor_counts == [1, 1] {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Hosted resources retained: maps={mapping_counts:?}, fds={descriptor_counts:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !std::fs::read_to_string("/proc/self/maps")
                .unwrap()
                .contains("memfd:shim-code")
        );
        drop(memory);
        drop(extra);
    }

    fn descriptors_named(name: &str) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .filter(|target| target.to_string_lossy().contains(name))
            .count()
    }
}
