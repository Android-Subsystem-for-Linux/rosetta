mod control;
mod frame;
mod lifecycle;
mod queue;
mod syscall;

use super::*;
use std::os::unix::net::UnixStream;

pub(super) struct Fixture {
    // 先停/释放 Executor，再释放控制 peer 与 kill writer，避免正常关闭变成基础设施故障。
    pub executor: Arc<Executor>,
    pub executor_initialization_ns: u64,
    pub client: zbus::Connection,
    pub memory: Memory,
    pub extra: Memory,
    pub config: Bootstrap,
    pub ready: Ready,
    pub reports: Arc<Mutex<Vec<[u32; 3]>>>,
    pub interrupt: Option<OwnedFd>,
    pub kill: OwnedFd,
}

impl Fixture {
    pub fn new(minimum: u64) -> Self {
        let memory = Memory::new(c"shim-hosted-memory", CODE_FILE + PAGE);
        let extra = Memory::new(c"shim-hosted-code", 4 * PAGE);
        memory.words(CODE_FILE, &[0x9100_1c00, 0x1400_0fff]); // add x0,x0,#7; b SECOND
        extra.words(0, &[0x9100_2401, 0xd53b_d042, 0xd400_0001]); // add x1,x0,#9; mrs x2,tpidr_el0; svc
        extra.words(PAGE, &[0xf900_0001, 0x1400_0000]); // str x1,[x0]; b .
        extra.words(3 * PAGE, &[0x9100_2c63, 0xd400_0001]); // add x3,x3,#11; svc
        let per_thread = SYSMSG__PER_THREAD_MEM_SIZE as u64;
        let stack = STUB + per_thread;
        let queue = stack + 2 * per_thread;
        let spinning = queue + Q_BYTES;
        let contexts = spinning + SYSMSG__SPINNING_QUEUE_MEM_SIZE as u64;
        let config = Bootstrap {
            minimum_capacity: minimum,
            stub_start: STUB,
            stub_end: contexts + CTX_BYTES,
            context_queue: queue,
            context_region: contexts,
            spinning_queue: spinning,
            sysmsg_stack: stack,
            per_thread_memory: per_thread,
            shared_stack_offset: SYSMSG__PER_THREAD_SHARED_STACK_OFFSET as u64,
            message_offset: SYSMSG__MSG_OFFSET_FROM_SHARED_STACK as u64,
            syscall_file_offset: 0,
            syscall_stub_address: stack,
            memory_file_id: 3,
            memory_descriptor_id: 1,
            deep_sleep_ticks: 100_000,
            maximum_threads: 2,
            ..Bootstrap::default()
        };
        let (server, client) = UnixStream::pair().unwrap();
        let (kill, writer) = Memory::pipe();
        let descriptors = vec![
            rustix::io::fcntl_dupfd_cloexec(&memory.fd, 0)
                .unwrap()
                .into_raw_fd(),
            server.into_raw_fd(),
            kill.into_raw_fd(),
        ];
        let initialization = Instant::now();
        let executor = Executor::new(
            config.encode_to_vec(),
            descriptors,
            rustix::process::getuid().as_raw(),
            std::env::temp_dir().to_string_lossy().into_owned(),
        )
        .unwrap();
        let executor_initialization_ns = initialization.elapsed().as_nanos() as u64;
        // 尚未读取 Ready，已能通过真正的双页协议执行映射命令。
        Self::raw_map(&memory, FIRST, PAGE, RX, 3, CODE_FILE, false);
        let ready = Ready::decode(executor.ready().as_slice()).unwrap();
        assert_eq!(ready.pid, std::process::id() as i32);
        assert!(ready.syscall_tid > 0 && ready.syscall_tid != ready.pid);
        assert_eq!(
            ready.capacity,
            if minimum == 0 { 256 << 30 } else { minimum }
        );
        let (client, reports) = Self::connect(client);
        let fixture = Self {
            executor,
            executor_initialization_ns,
            client,
            memory,
            extra,
            config,
            ready,
            reports,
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
