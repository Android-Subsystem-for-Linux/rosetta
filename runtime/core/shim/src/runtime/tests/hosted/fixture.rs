mod control;
mod frame;
mod lifecycle;
mod queue;
mod syscall;

use super::*;
use crate::runtime::hosted::Attached;

pub(super) struct Fixture {
    // 先停/释放 Executor，再释放 kill writer，避免正常关闭变成基础设施故障。
    pub executor: Arc<Executor>,
    pub memory: Memory,
    pub extra: Memory,
    pub config: Bootstrap,
    pub ready: Ready,
    pub interrupt: Option<OwnedFd>,
    pub kill: OwnedFd,
}

impl Fixture {
    pub fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::tests::hosted::{name}"))
    }

    pub fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }

    pub fn new(minimum: u64) -> Self {
        let memory = Memory::new(c"shim-hosted-memory", CODE_FILE + PAGE);
        let extra = Memory::new(c"shim-hosted-code", 4 * PAGE);
        memory.words(CODE_FILE, &[0x9100_1c00, 0x1400_0fff]); // add x0,x0,#7; b SECOND
        extra.words(0, &[0x9100_2401, 0xd53b_d042, 0xd400_0001]); // add x1,x0,#9; mrs x2,tpidr_el0; svc
        extra.words(PAGE, &[0xf900_0001, 0x1400_0000]); // str x1,[x0]; b .
        extra.words(3 * PAGE, &[0x9100_2c63, 0xd400_0001]); // add x3,x3,#11; svc
        let config = Bootstrap {
            minimum_capacity: minimum,
            syscall_file_offset: 0,
            syscall_sysmsg_id: 0,
            memory_file_id: 3,
            memory_descriptor_id: 1,
            deep_sleep_ticks: 100_000,
            maximum_threads: 2,
            ..Bootstrap::default()
        };
        let queue = config.context_queue();
        let spinning = queue + Q_BYTES;
        let contexts = config.context_region();
        let (kill, writer) = Memory::pipe();
        let memory_dup = rustix::io::fcntl_dupfd_cloexec(&memory.fd, 0)
            .unwrap()
            .into_raw_fd();
        let Attached {
            executor,
            proc_fd_dir,
            proc_limits_file,
        } = Executor::open(
            &config.encode_to_vec(),
            memory_dup,
            kill.into_raw_fd(),
            None,
        )
        .unwrap();
        let fd_stat = rustix::fs::fstat(&proc_fd_dir).unwrap();
        assert_eq!(fd_stat.st_mode & libc::S_IFMT, libc::S_IFDIR);
        let mut limits_buf = [0u8; 4096];
        let n = rustix::io::read(&proc_limits_file, &mut limits_buf).unwrap();
        assert!(
            std::str::from_utf8(&limits_buf[..n])
                .unwrap()
                .contains("Max open files")
        );
        drop(proc_fd_dir);
        drop(proc_limits_file);
        // 尚未读取 Ready，已能通过真正的双页协议执行映射命令。
        Self::raw_map(&memory, FIRST, PAGE, RX, 3, CODE_FILE, false);
        let ready = Ready::decode(executor.ready().as_slice()).unwrap();
        assert_eq!(ready.pid, std::process::id() as i32);
        assert!(ready.syscall_tid > 0 && ready.syscall_tid != ready.pid);
        assert_eq!(
            ready.capacity,
            if minimum == 0 { 336 << 30 } else { minimum }
        );
        let fixture = Self {
            executor,
            memory,
            extra,
            config,
            ready,
            interrupt: None,
            kill: writer,
        };
        fixture.import_file();
        fixture.initialize_queue();
        for (address, length, protection, fd, offset, anonymous) in [
            (queue, Q_BYTES, RW, 3, Q_FILE, false),
            (contexts, CTX_BYTES, RW, 3, CTX_FILE, false),
            (
                spinning,
                SYSMSG__SPINNING_QUEUE_MEM_SIZE as u64,
                RW,
                0,
                0,
                true,
            ),
            (SECOND, PAGE, RX, 11, 0, false),
            (LOOP, PAGE, RX, 11, PAGE, false),
            (DATA, PAGE, RW, 11, 2 * PAGE, false),
        ] {
            fixture.map(address, length, protection, fd, offset, anonymous);
        }
        fixture
    }
}
