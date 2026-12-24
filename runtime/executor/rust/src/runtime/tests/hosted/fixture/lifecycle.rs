use super::*;
use std::path::Path;

impl Fixture {
    pub fn start(&mut self) -> i32 {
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
            memory,
            extra,
            interrupt,
            kill,
            ..
        } = self;
        drop(executor);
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
