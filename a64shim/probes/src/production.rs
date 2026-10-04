//! 使用产品 Engine、原版 sysmsg 与 syscall 页的执行级探针。
mod matrix;
use a64shim::{
    abi::{
        GuestImage,
        shm::{
            CONTEXT_BYTES, FAULT, INVALID_THREAD, Producer, QUEUE_BYTES, Region, SYSCALL,
            SyscallMessage,
        },
    },
    runtime::{bootstrap::Bootstrap, engine::{Engine, EngineError}, signal, sys},
};
use rustix::{
    fs::{MemfdFlags, ftruncate, memfd_create},
    net::{AddressFamily, SocketFlags, SocketType, socketpair},
};
use std::{
    fs::File,
    os::{
        fd::{AsRawFd, IntoRawFd},
        unix::fs::FileExt,
    },
    sync::Arc,
    time::{Duration, Instant},
};

const CODE: u64 = 0x10000;
const STACK: u64 = 0x800000;
const DATA: u64 = 2 << 30;
const COURIER_DATA: u64 = DATA + 4096;
const CODE_FILE: u64 = 22 << 20;
const DATA_FILE: u64 = 23 << 20;
const QUEUE_FILE: u64 = 0;
const CONTEXT_FILE: u64 = 1 << 20;
const SYSCALL_FILE: u64 = 20 << 20;

pub type CodeWriter<'a> = dyn FnMut(&File, u64, &[u8]) -> Result<(), String> + 'a;

fn image_difference(actual: &GuestImage, expected: &GuestImage) -> String {
    let regs: Vec<_> = actual.regs.iter().zip(&expected.regs).enumerate()
        .filter(|(_, (a, e))| a != e).map(|(n, (a, e))| format!("x{n}={a:#x}/{e:#x}")).collect();
    let vectors: Vec<_> = actual.vectors.iter().zip(&expected.vectors).enumerate()
        .filter(|(_, (a, e))| a != e).map(|(n, _)| n).collect();
    format!("regs={regs:?}, Q={vectors:?}, pc={:#x}/{:#x}, sp={:#x}/{:#x}, tls={:#x}/{:#x}, pstate={:#x}/{:#x}, fpsr={:#x}/{:#x}, fpcr={:#x}/{:#x}",
        actual.pc, expected.pc, actual.sp, expected.sp, actual.tpidr, expected.tpidr,
        actual.pstate, expected.pstate, actual.fpsr, expected.fpsr, actual.fpcr, expected.fpcr)
}

struct Harness {
    engine: Arc<Engine>,
    file: File,
    sender: SyscallMessage,
    producer: Producer,
    tids: [i32; 3],
    courier: std::os::fd::OwnedFd,
}
impl Harness {
    fn new(directory: &str) -> Result<Self, String> {
        let file =
            File::from(memfd_create(c"dbt-probe", MemfdFlags::CLOEXEC).map_err(|e| e.to_string())?);
        ftruncate(&file, 32 << 20).map_err(|e| e.to_string())?;
        let (courier, peer) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| e.to_string())?;
        let stub = 1 << 47;
        let config = Bootstrap {
            minimum_capacity: 0,
            stub_start: stub,
            stub_end: stub + (18 << 20),
            context_queue: stub + (1 << 20),
            context_region: stub + (2 << 20),
            spinning_queue: stub + (1 << 20) + 65536,
            sysmsg_stack: stub + 32768,
            per_thread_memory: 32768,
            shared_stack_offset: 16384,
            message_offset: 12288,
            syscall_file_offset: SYSCALL_FILE,
            syscall_stub_address: stub + 32768,
            memory_file_id: file.as_raw_fd(),
            deep_sleep_ticks: 480,
            maximum_threads: 3,
            hwcap1: sys::hardware_capabilities(),
            hwcap2: 0,
            thread_priority: 0,
            cache_directory: directory.into(),
        };
        let sender = SyscallMessage::new(
            Region::map_file(&file, SYSCALL_FILE, 8192, true).map_err(|e| e.to_string())?,
        )
        .map_err(str::to_owned)?;
        let producer = Producer::new(
            Region::map_file(&file, QUEUE_FILE, QUEUE_BYTES, true).map_err(|e| e.to_string())?,
            Region::map_file(&file, CONTEXT_FILE, CONTEXT_BYTES, true)
                .map_err(|e| e.to_string())?,
        )
        .map_err(str::to_owned)?;
        let engine = Engine::attach(
            config.clone(),
            vec![
                file.try_clone().map_err(|e| e.to_string())?.into_raw_fd(),
                peer.into_raw_fd(),
            ],
        )
        .map_err(|e| {
            log::error!("attach 失败: {e}; native maps:\n{}", std::fs::read_to_string("/proc/self/maps").unwrap_or_default());
            e.to_string()
        })?;
        // 保留发送端引用直到引擎停止,禁止把提前关 FD 当作死亡。
        let mut result = Self {
            engine,
            file,
            sender,
            producer,
            tids: [0; 3],
            courier,
        };
        result.map(config.context_queue, 36864, 3, QUEUE_FILE)?;
        result.map(config.context_region, CONTEXT_BYTES as u64, 3, CONTEXT_FILE)?;
        result.map_anon(config.spinning_queue, 4096)?;
        result.map_anon(config.sysmsg_stack + 32768, 32768)?;
        result.map(CODE, 4096, 5, CODE_FILE)?;
        result.map(DATA, 4096, 3, DATA_FILE)?;
        result.map(STACK, 4096, 3, 24 << 20)?;
        result.tids[1] = result.engine.create_thread(1).map_err(|e| e.to_string())?;
        result.engine.start_thread(1).map_err(|e| e.to_string())?;
        Ok(result)
    }
    fn map(&self, address: u64, length: u64, protection: u64, offset: u64) -> Result<(), String> {
        let result = self.sender.call(
            libc::SYS_mmap as u64,
            [
                address,
                length,
                protection,
                (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                self.file.as_raw_fd() as u64,
                offset,
            ],
        );
        if result != address as i64 {
            return Err(format!("mmap 返回 {result},期望 {address}"));
        }
        Ok(())
    }
    fn map_anon(&self, address: u64, length: u64) -> Result<(), String> {
        let result = self.sender.call(
            libc::SYS_mmap as u64,
            [
                address,
                length,
                3,
                (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED) as u64,
                u64::MAX,
                0,
            ],
        );
        if result != address as i64 {
            return Err(format!("匿名 mmap 返回 {result}"));
        }
        Ok(())
    }
    fn code(&self, words: &[u32]) -> Result<(), String> {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.file
            .write_all_at(&bytes, CODE_FILE)
            .map_err(|e| e.to_string())?;
        // 这里验证同址重映射失效。无通知外部写入的 SMC 另有专项,
        // 不把此探针误标为完整的跨进程一致性证明。
        self.map(CODE, 4096, 5, CODE_FILE)
    }
    fn run(&self, image: &GuestImage) -> (u32, GuestImage, [u8; 128]) {
        self.producer.publish(1, image);
        self.producer.wait(1)
    }
    fn bounded_result(&self, name: &str) -> Result<(u32, GuestImage, [u8; 128]), String> {
        let deadline = Instant::now();
        while self.producer.state(1) == a64shim::abi::shm::NONE {
            if deadline.elapsed() > Duration::from_secs(5) {
                let _ = self.interrupt_context(1);
                return Err(format!("{name} 在 5 秒内未完成"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(self.producer.wait(1))
    }

    fn check_fd_order(&self, image: &GuestImage) -> Result<(), String> {
        let retained = self.engine.probe_file_count();
        let rejected = File::from(
            memfd_create(c"dbt-rejected-map", MemfdFlags::CLOEXEC).map_err(|e| e.to_string())?,
        );
        let accepted = File::from(
            memfd_create(c"dbt-accepted-map", MemfdFlags::CLOEXEC).map_err(|e| e.to_string())?,
        );
        for file in [&rejected, &accepted] {
            ftruncate(file, 4096).map_err(|e| e.to_string())?;
        }
        rejected
            .write_all_at(&11u64.to_ne_bytes(), 0)
            .map_err(|e| e.to_string())?;
        accepted
            .write_all_at(&29u64.to_ne_bytes(), 0)
            .map_err(|e| e.to_string())?;
        let flags = (libc::MAP_SHARED | libc::MAP_FIXED) as u64;
        let (_, capacity) = self.engine.probe_window();
        for (address, length, request_flags, offset, errno) in [
            (COURIER_DATA + 1, 4096, flags, 0, libc::EINVAL),
            (COURIER_DATA, 0, flags, 0, libc::EINVAL),
            (COURIER_DATA, 4096, libc::MAP_SHARED as u64, 0, libc::EINVAL),
            (capacity, 4096, flags, 0, libc::ENOMEM),
            (COURIER_DATA, 4096, flags, 1, libc::EINVAL),
        ] {
            sys::probe_send_fd(&self.courier, &rejected).map_err(|e| e.to_string())?;
            let result = self.sender.call(
                libc::SYS_mmap as u64,
                [
                    address,
                    length,
                    3,
                    request_flags,
                    rejected.as_raw_fd() as u64,
                    offset,
                ],
            );
            if result != -i64::from(errno) {
                return Err(format!("失败 mmap 返回 {result},期望 errno={errno}"));
            }
            sys::probe_send_fd(&self.courier, &accepted).map_err(|e| e.to_string())?;
            let result = self.sender.call(
                libc::SYS_mmap as u64,
                [COURIER_DATA, 4096, 3, flags, accepted.as_raw_fd() as u64, 0],
            );
            if result != COURIER_DATA as i64 {
                return Err(format!("后续文件 mmap 返回 {result}"));
            }
            self.code(&[0xf9400020, 0xd4000001])?;
            let mut input = image.clone();
            input.regs[1] = COURIER_DATA;
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL || actual.regs[0] != 29 {
                return Err(format!(
                    "失败 mmap 后 FD 顺序错误: state={state} value={}",
                    actual.regs[0]
                ));
            }
            let result = self
                .sender
                .call(libc::SYS_munmap as u64, [COURIER_DATA, 4096, 0, 0, 0, 0]);
            if result != 0 {
                return Err(format!("FD 顺序探针解除映射返回 {result}"));
            }
            if self.engine.probe_file_count() != retained {
                return Err("失败/解除 mmap 后 backing 身份索引没有回收".into());
            }
        }
        Ok(())
    }

    fn check_fd_interrupt(&self) -> Result<(), String> {
        let file = File::from(memfd_create(c"dbt-interrupted-fd", MemfdFlags::CLOEXEC).map_err(|e| e.to_string())?);
        ftruncate(&file, 4096).map_err(|e| e.to_string())?;
        let value = 0x31415926u64;
        file.write_all_at(&value.to_ne_bytes(), 0).map_err(|e| e.to_string())?;
        let (sender, receiver) = socketpair(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None).map_err(|e| e.to_string())?;
        let before = sys::probe_receive_interrupts();
        let (ready, taken) = std::sync::mpsc::sync_channel(1);
        let join = std::thread::spawn(move || {
            signal::probe_with_control_signal(|| {
                ready.send(sys::native_tid()).map_err(|e| e.to_string())?;
                sys::receive_fd(&receiver).map_err(|e| e.to_string())
            }).map_err(|e| e.to_string())?
        });
        let tid = taken.recv().map_err(|e| e.to_string())?;
        // 独立的空通道保证接收者真正阻塞。重复投递控制信号,完成
        // 后必须观测到真实 EINTR,不能将“信号尚未送到”当成通过。
        let mut signal_error = None;
        for _ in 0..16 {
            let result = sys::syscall(libc::SYS_tgkill as u64, [sys::pid() as u64, tid as u64, libc::SIGCHLD as u64, 0, 0, 0]);
            if result != 0 {
                signal_error = Some(format!("FD 接收中断投递失败: {result}"));
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let sent = sys::probe_send_fd(&sender, &file);
        drop(sender); // 出错路径也让 recvmsg 观察到 HUP 后结束。
        let received = join.join().map_err(|_| "FD 接收中断线程 panic".to_owned())??;
        sent.map_err(|e| e.to_string())?;
        if let Some(error) = signal_error {
            return Err(error);
        }
        let mut bytes = [0u8; 8];
        if sys::probe_receive_interrupts() == before
            || sys::file_bytes(&received, 0, &mut bytes).map_err(|e| e.to_string())? != 8
            || u64::from_ne_bytes(bytes) != value
        {
            return Err("真实 EINTR 后未继续消费原来这一份 FD".into());
        }
        Ok(())
    }

    fn check_syscall_resume(&self, original: &GuestImage) -> Result<(), String> {
        self.code(&vec![0xd4000001; 16])?;
        // 预热所有续跑入口,后续失败不能被“下一块尚未翻译”掩盖。
        for offset in 1..16 {
            let mut input = original.clone();
            input.pc = CODE + offset * 4;
            let (state, _, _) = self.run(&input);
            if state != SYSCALL {
                return Err("syscall 续跑入口预热失败".into());
            }
        }
        let (state, mut image, _) = self.run(original);
        if state != SYSCALL {
            return Err("syscall 快续跑首个现场失败".into());
        }
        let before = self.engine.probe_syscall_paths();
        image.regs[0] = 123;
        let (state, actual, _) = self.run(&image);
        if state != SYSCALL
            || actual.regs != image.regs
            || actual.pc != image.pc + 4
            || self.engine.probe_syscall_paths().0 <= before.0
        {
            return Err("只有 x0 变化时未进入生产快续跑".into());
        }
        image = actual;
        let changes: &[(&str, fn(&mut GuestImage))] = &[
            ("xor_cancel", |i| {
                i.regs[4] ^= 7;
                i.regs[5] ^= 7;
            }),
            ("fpsr", |i| i.fpsr ^= 1),
            ("fpcr", |i| i.fpcr ^= 1 << 22),
            ("tpidr", |i| i.tpidr ^= 0x1234),
            ("vectors", |i| {
                i.vectors[3][5] ^= 0x40;
                i.vectors[7][5] ^= 0x40;
            }),
            ("pstate", |i| i.pstate ^= 1 << 29),
        ];
        for (name, change) in changes {
            let before = self.engine.probe_syscall_paths();
            change(&mut image);
            let (state, actual, _) = self.run(&image);
            if state != SYSCALL
                || actual.regs != image.regs
                || actual.pc != image.pc + 4
                || actual.vectors != image.vectors
                || actual.tpidr != image.tpidr
                || actual.fpsr != image.fpsr
                || actual.fpcr != image.fpcr
                || actual.pstate & 0xf1000000 != image.pstate & 0xf1000000
                || self.engine.probe_syscall_paths().0 != before.0
                || self.engine.probe_syscall_paths().1 <= before.1
            {
                return Err(format!("{name} 变化时生产续跑路径或现场不正确"));
            }
            image = actual;
        }
        Ok(())
    }

    fn wait_owned(&self, id: u32) -> Result<u32, String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let handle = self.producer.thread_id(id);
            if handle != INVALID_THREAD {
                return Ok(handle);
            }
            std::thread::yield_now();
        }
        Err(format!("上下文 {id} 未被队列领取"))
    }

    fn check_exclusive_tls_pressure(&self, original: &GuestImage) -> Result<(), String> {
        let value = 0x123456789abcdef0u64;
        self.file
            .write_all_at(&value.to_ne_bytes(), DATA_FILE)
            .map_err(|e| e.to_string())?;
        let mut words = vec![0xc85f7c20];
        words.extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
        words.extend([
            0xd51bd051, // msr tpidr_el0,x17
            0xd53bd05c, // mrs x28,tpidr_el0
            0xc8027c20,
            0x35fffba2, // cbnz w2,ldxr (-35 instructions)
            0xd4000001,
        ]);
        self.code(&words)?;
        let mut input = original.clone();
        input.regs[1] = DATA;
        let (state, actual, _) = self.run(&input);
        let mut expected = input;
        expected.regs[0] = value;
        expected.regs[2] = 0;
        expected.regs[28] = expected.regs[17];
        expected.tpidr = expected.regs[17];
        expected.pc = CODE + words.len() as u64 * 4;
        if state != SYSCALL
            || !actual.can_resume_same(&expected)
            || actual.regs[0] != value
        {
            return Err(format!("独占区域的全 GPR 压力、虚拟 TLS 或 Q 保存失败: state={state}, {}", image_difference(&actual, &expected)));
        }
        self.code(&[
            0xc85f7c20, 0xaa0103e3, 0xd53bd044, 0xc8027c60, 0x35ffff82,
            0xaa1f03e3, 0xd4000001,
        ])?;
        let mut input = original.clone();
        input.regs[1] = DATA;
        let (state, actual, _) = self.run(&input);
        let mut expected = input;
        expected.regs[0] = value;
        expected.regs[2] = 0;
        expected.regs[3] = 0;
        expected.regs[4] = expected.tpidr;
        expected.pc = CODE + 7 * 4;
        if state != SYSCALL || !actual.can_resume_same(&expected) || actual.regs[0] != value {
            return Err(format!("独占区间的换基址、只读 TLS 或临时 GPR 原值失败: state={state}, {}", image_difference(&actual, &expected)));
        }
        Ok(())
    }

    fn check_syscall_handoff(&self, original: &GuestImage) -> Result<(), String> {
        self.code(&[0xd4000001, 0xd2800020, 0xd4000001])?;
        let mut next = original.clone();
        next.pc = CODE + 4;
        let (state, _, _) = self.run(&next);
        if state != SYSCALL {
            return Err("syscall 写入检查预热失败".into());
        }
        let (state, waiting, _) = self.run(original);
        if state != SYSCALL || waiting.pc != next.pc {
            return Err("syscall 写入检查没有进入等待现场".into());
        }
        // 只改写真实 backing，不通知 sentry，也不使用额外协调协议。
        let before = self.engine.probe_syscall_paths();
        self.file.write_all_at(&0xd2800040u32.to_ne_bytes(), CODE_FILE + 4).map_err(|e| e.to_string())?;
        self.producer.publish(1, &waiting);
        let (state, actual, _) = self.producer.wait(1);
        let mut expected = waiting;
        expected.regs[0] = 2;
        expected.pc = CODE + 12;
        if state != SYSCALL
            || !actual.can_resume_same(&expected)
            || actual.regs[0] != expected.regs[0]
            || self.engine.probe_syscall_paths().0 != before.0
        {
            return Err("syscall 等待期间写入后执行了旧缓存或破坏现场".into());
        }

        self.code(&[0xd4000001; 4])?;
        let (_, waiting, _) = self.run(original);
        let before = self.engine.probe_syscall_paths();
        // 即使完整现场相等,不同 ContextID 仍须走任务切换和全量恢复。
        self.producer.publish(2, &waiting);
        let (state, actual, _) = self.producer.wait(2);
        expected = waiting;
        expected.pc += 4;
        if state != SYSCALL
            || !actual.can_resume_same(&expected)
            || actual.regs[0] != expected.regs[0]
            || self.engine.probe_syscall_paths().0 != before.0
            || self.engine.probe_syscall_paths().1 <= before.1
        {
            return Err("不同上下文的 syscall 交接或完整现场失败".into());
        }
        Ok(())
    }

    fn check_sp_destination_pin(&self, original: &GuestImage) -> Result<(), String> {
        self.file.write_all_at(&17u64.to_ne_bytes(), DATA_FILE).map_err(|e| e.to_string())?;
        self.file.write_all_at(&29u64.to_ne_bytes(), DATA_FILE + 8).map_err(|e| e.to_string())?;
        self.code(&[0xf9400001, 0x14000001, 0xf9000be2, 0xf9400be0, 0xf9400003, 0xd4000001])?;
        let mut input = original.clone();
        input.regs[0] = DATA; input.regs[2] = DATA + 8;
        input.sp -= 32; // 原始 SP 是已映射页的顶端。
        let (state, actual, _) = self.run(&input);
        let mut expected = input.clone();
        expected.regs[0] = DATA + 8; expected.regs[1] = 17; expected.regs[3] = 29;
        expected.pc = CODE + 24;
        if state != SYSCALL || !actual.can_resume_same(&expected) || actual.regs[0] != expected.regs[0] {
            return Err(format!("SP load reused inherited pin: {}", image_difference(&actual, &expected)));
        }
        Ok(())
    }

    fn check_general_exclusive(&self, original: &GuestImage) -> Result<(), String> {
        let mut cases = Vec::new();
        for (name, target, dynamic) in [
            ("exclusive_dynamic", 32usize, true),
            ("exclusive_cross_page", 1024usize, false),
            ("exclusive_dynamic_cross_page", 1024usize, true),
        ] {
            let mut words = vec![0xd503201f; target + 3];
            words[..3].copy_from_slice(&[
                0xc85f7c20, 0x91000400,
                if dynamic { 0xd61f00a0 } else { 0x14000000 | (target as u32 - 2) },
            ]);
            words[target..].copy_from_slice(&[
                0xc8027c20,
                0x35000002 | ((-(target as i32 + 1) as u32 & 0x7ffff) << 5),
                0xd4000001,
            ]);
            cases.push((name, words, Some(CODE + target as u64 * 4)));
        }
        let mut pressure = vec![0xc85f7c20];
        pressure.extend((0..31).map(|reg| 0x91000000 | (reg << 5) | reg));
        pressure.extend((0..32).map(|reg| 0x4ea01c00 | (reg << 16) | (reg << 5) | reg));
        pressure.extend([0x91000400, 0xc8027c20, 0x35000002 | ((-66i32 as u32 & 0x7ffff) << 5), 0xd4000001]);
        cases.push(("exclusive_all_gpr_and_q", pressure, None));
        for (name, words, target) in cases {
            log::info!("check={name}");
            self.file.write_all_at(&41u64.to_ne_bytes(), DATA_FILE).map_err(|e| e.to_string())?;
            self.code(&words)?;
            if words.len() > 1024 { self.map(CODE + 4096, 4096, 5, CODE_FILE + 4096)?; }
            let mut input = original.clone();
            input.regs[1] = DATA;
            if let Some(target) = target { input.regs[5] = target; }
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result(name)?;
            if name == "exclusive_cross_page"
                && self.engine.probe_source_word_count(CODE).is_none_or(|words| words < 1025) {
                return Err("跨页独占仍被执行端读取上限拆开".into());
            }
            let mut expected = input;
            expected.regs[0] = 42;
            expected.regs[2] = 0;
            expected.pc = CODE + words.len() as u64 * 4;
            let mut memory = [0; 8];
            self.file.read_exact_at(&mut memory, DATA_FILE).map_err(|e| e.to_string())?;
            if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected)
                || u64::from_ne_bytes(memory) != 42 {
                return Err(format!("{name} 未成功或现场错误: state={state}, {}", image_difference(&actual, &expected)));
            }
            if words.len() > 1024 && self.sender.call(libc::SYS_munmap as u64, [CODE + 4096, 4096, 0, 0, 0, 0]) != 0 {
                return Err(format!("{name} 跨页映射解除失败"));
            }
        }
        for taken in [false, true] {
            log::info!("check=exclusive_abandoned_call taken={taken}");
            self.file.write_all_at(&41u64.to_ne_bytes(), DATA_FILE).map_err(|e| e.to_string())?;
            self.code(&[0xc85f7c20, 0xb5000062, 0xc8037c20, 0xd4000001,
                0x94000004, 0xd503201f, 0xd503201f, 0xd503201f, 0xd4000001])?;
            let mut input = original.clone();
            input.regs[1] = DATA; input.regs[2] = u64::from(taken);
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("独占放弃路径 BL")?;
            let mut expected = input;
            expected.regs[0] = 41;
            if taken { expected.regs[30] = CODE + 20; expected.pc = CODE + 36; }
            else { expected.regs[3] = 0; expected.pc = CODE + 16; }
            let mut memory = [0; 8];
            self.file.read_exact_at(&mut memory, DATA_FILE).map_err(|e| e.to_string())?;
            if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected)
                || u64::from_ne_bytes(memory) != 41 {
                return Err(format!("exclusive abandoned call: state={state}, {}", image_difference(&actual, &expected)));
            }
        }
        Ok(())
    }

    fn check_indirect_fetch_faults(&self, original: &GuestImage) -> Result<(), String> {
        let (_, capacity) = self.engine.probe_window();
        for reg in [5usize, 16, 17, 28, 30] {
            self.code(&[0xd61f0000 | ((reg as u32) << 5)])?;
            for target in [CODE + 1, capacity, u64::MAX - 3, CODE + 0x200000, 0] {
                let mut input = original.clone();
                input.regs[reg] = target;
                self.producer.publish(1, &input);
                let (state, actual, info) = self.bounded_result("动态取指故障")?;
                let signo = if target & 3 != 0 { libc::SIGBUS } else { libc::SIGSEGV };
                if state != FAULT || actual.pc != target || actual.regs != input.regs
                    || actual.sp != input.sp || actual.vectors != input.vectors || actual.tpidr != input.tpidr
                    || actual.pstate & 0xf1000000 != input.pstate & 0xf1000000
                    || i32::from_ne_bytes(info[..4].try_into().unwrap()) != signo
                    || i32::from_ne_bytes(info[8..12].try_into().unwrap()) != 1
                    || u64::from_ne_bytes(info[16..24].try_into().unwrap()) != target {
                    return Err(format!("BR x{reg} 目标 {target:#x} 的取指故障错误: state={state}, signo={}, code={}, addr={:#x}, {}",
                        i32::from_ne_bytes(info[..4].try_into().unwrap()), i32::from_ne_bytes(info[8..12].try_into().unwrap()),
                        u64::from_ne_bytes(info[16..24].try_into().unwrap()), image_difference(&actual, &input)));
                }
            }
        }
        Ok(())
    }

    fn check_unnotified_source(&self, original: &GuestImage) -> Result<(), String> {
        let mut words = vec![0xd503201f; 10];
        words[0] = 0xd4000001;
        words[1] = 0x14000007; // 下一入口跳到 CODE+32。
        words[8] = 0xd2800020;
        words[9] = 0xd4000001;
        self.code(&words)?;
        let mut target = original.clone();
        target.pc = CODE + 32;
        let _ = self.run(&target); // 先发布后继,让前驱可以发布不可变直连。
        let mut branch = original.clone();
        branch.pc = CODE + 4;
        let (state, actual, _) = self.run(&branch);
        if state != SYSCALL || actual.regs[0] != 1 { return Err("源码快照检查预热失败".into()); }
        let (_, waiting, _) = self.run(original);
        // 不调用 mmap、租约或 IC。模拟停住 task 后由树外写入源码,
        // 入口 BR 自身不变;必须检查后继并撤销旧的直连前驱。
        self.file.write_all_at(&0xd2800040u32.to_ne_bytes(), CODE_FILE + 32).map_err(|e| e.to_string())?;
        let (state, actual, _) = self.run(&waiting);
        if state != SYSCALL || actual.regs[0] != 2 || actual.pc != CODE + 40 {
            return Err("无内核通知的源码改写仍命中旧直连后继".into());
        }
        Ok(())
    }

    fn check_instruction_sync(&self, original: &GuestImage, write: &mut CodeWriter<'_>) -> Result<(), String> {
        self.engine.probe_pause_source_observer(true);
        let result = (|| {
            for synchronize in [false, true] {
                self.code(&[
                    0x52800022, // mov w2,#1
                    0x889ffc62, // stlr w2,[x3]: 已实际进入 guest
                    0x88dffc22, // ldar w2,[x1]
                    0x34ffffe2, // cbz w2,CODE+8
                    if synchronize { 0xd5033fdf } else { 0xd503201f },
                    0x14000003, // b CODE+32
                    0xd503201f, 0xd503201f,
                    0xd2800020, 0xd4000001,
                ])?;
                self.file.write_all_at(&1u32.to_ne_bytes(), DATA_FILE).map_err(|e| e.to_string())?;
                let mut input = original.clone();
                input.regs[1] = DATA;
                input.regs[3] = DATA + 4;
                let (state, old, _) = self.run(&input);
                if state != SYSCALL || old.regs[0] != 1 { return Err("ISB 同步检查预热失败".into()); }
                self.file.write_all_at(&[0; 8], DATA_FILE).map_err(|e| e.to_string())?;
                self.producer.publish(1, &input);
                self.wait_taken(1)?;
                let deadline = Instant::now();
                loop {
                    let mut seen = [0; 4];
                    self.file.read_exact_at(&mut seen, DATA_FILE + 4).map_err(|e| e.to_string())?;
                    if u32::from_ne_bytes(seen) == 1 { break; }
                    if deadline.elapsed() > Duration::from_secs(5) {
                        self.interrupt_context(1)?;
                        let _ = self.producer.wait(1);
                        return Err("ISB 检查未进入 guest 等待循环".into());
                    }
                    std::thread::sleep(Duration::from_micros(50));
                }
                // 无队列重取、映射操作或观察线程兜底。NOP 对照须仍是
                // 已缓存的旧后继;ISB 必须看见改码后的值。
                write(&self.file, CODE_FILE + 32, &0xd2800040u32.to_ne_bytes())?;
                self.file.write_all_at(&1u32.to_ne_bytes(), DATA_FILE).map_err(|e| e.to_string())?;
                let (state, actual, _) = self.bounded_result("ISB 即时源码同步")?;
                let mut expected = input;
                expected.regs[0] = if synchronize { 2 } else { 1 };
                expected.regs[2] = 1;
                expected.pc = CODE + 40;
                if state != SYSCALL || actual.regs != expected.regs || actual.vectors != expected.vectors
                    || actual.sp != expected.sp || actual.pc != expected.pc || actual.tpidr != expected.tpidr
                    || actual.pstate != expected.pstate || actual.fpsr != expected.fpsr || actual.fpcr != expected.fpcr {
                    return Err(format!("ISB 同步或 NOP 对照失败(sync={synchronize}): {}", image_difference(&actual, &expected)));
                }
            }
            Ok(())
        })();
        self.engine.probe_pause_source_observer(false);
        result
    }

    fn check_running_source(&self, original: &GuestImage, write: &mut CodeWriter<'_>) -> Result<(), String> {
        let alias = CODE + 8192;
        self.code(&[0x14000000])?;
        self.map(alias, 4096, 5, CODE_FILE)?;
        // 先让第二处别名也拥有已发布块,再中断它。随后正文中的纯
        // 指令循环没有 syscall/队列重取,只能由源码观察机制发现写入。
        let mut input = original.clone();
        input.pc = alias;
        self.producer.publish(1, &input);
        self.wait_taken(1)?;
        self.interrupt_context(1)?;
        let _ = self.producer.wait(1);
        self.producer.publish(1, original);
        self.wait_taken(1)?;
        self.engine.probe_signal_synchronization().map_err(|e| e.to_string())?;
        write(&self.file, CODE_FILE, &0xd4000001u32.to_ne_bytes())?;
        let deadline = Instant::now();
        while self.producer.state(1) == a64shim::abi::shm::NONE {
            if deadline.elapsed() > Duration::from_secs(5) {
                self.interrupt_context(1)?;
                let _ = self.producer.wait(1);
                return Err("运行中的源码改写未被执行端发现".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (state, actual, _) = self.producer.wait(1);
        if state != SYSCALL || actual.pc != CODE + 4 || actual.regs != original.regs || actual.vectors != original.vectors {
            return Err("运行中源码改写的暂停、重译或现场失败".into());
        }
        let (state, actual, _) = self.run(&input);
        if state != SYSCALL || actual.pc != alias + 4 {
            return Err("运行中改写后仍有代码别名命中旧循环".into());
        }
        if self.sender.call(libc::SYS_munmap as u64, [alias, 4096, 0, 0, 0, 0]) != 0 {
            return Err("运行中改写检查的别名解除失败".into());
        }
        Ok(())
    }

    fn check_guest_code_store(&self, original: &GuestImage) -> Result<(), String> {
        let alias = CODE + 8192;
        let mut words = vec![0xd503201f; 130];
        words[..4].copy_from_slice(&[0x52800800, 0x72ba5000, 0xb9000020, 0xd4000001]);
        words[128] = 0xd2800020;
        words[129] = 0xd4000001;
        self.code(&words)?;
        self.map(alias, 4096, 3, CODE_FILE)?;
        let mut target = original.clone();
        target.pc = CODE + 512;
        let _ = self.run(&target);
        let (protected, before) = self.engine.probe_code_protection(alias + 512);
        if !protected { return Err("源码的可写别名没有安装 DBT 保护".into()); }
        let mut writer = original.clone();
        writer.regs[1] = alias + 512;
        let (state, actual, _) = self.run(&writer);
        if state != SYSCALL || actual.pc != CODE + 16 || actual.regs[0] != 0xd2800040
            || self.engine.probe_code_protection(alias + 512).1 <= before {
            return Err("guest 代码写入保护故障未失效并重试原 store".into());
        }
        let checks = self.engine.probe_source_checks();
        let (state, actual, _) = self.run(&target);
        if state != SYSCALL || actual.regs[0] != 2 || actual.pc != CODE + 520 {
            return Err("guest store 后仍命中旧源码".into());
        }
        if self.engine.probe_source_checks() <= checks { return Err("脏代码页未通过必需源码校验入口".into()); }
        // 同样的写入对真正只读的 guest 映射必须成为真实故障,
        // 不能被 DBT 标记误吞或恢复写权限。
        if self.sender.call(libc::SYS_mprotect as u64, [alias, 4096, 1, 0, 0, 0]) != 0 {
            return Err("代码写入探针 mprotect 失败".into());
        }
        let before = self.engine.probe_code_protection(alias + 512).1;
        let (state, actual, info) = self.run(&writer);
        if state != FAULT || actual.pc != CODE + 8
            || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
            || self.engine.probe_code_protection(alias + 512).1 != before {
            return Err("真实 guest 只读故障被代码保护逻辑吞掉".into());
        }
        if self.sender.call(libc::SYS_munmap as u64, [alias, 4096, 0, 0, 0, 0]) != 0 {
            return Err("guest 代码写入别名解除失败".into());
        }
        Ok(())
    }

    fn check_dirty_exclusive_backedge(&self, original: &GuestImage, write: &mut CodeWriter<'_>) -> Result<(), String> {
        let alias = CODE + 8192;
        let target_pc = CODE + 512;
        let mut words = vec![0xd503201f; 135];
        words[..4].copy_from_slice(&[0x52807c60, 0x72b54080, 0xb9000020, 0xd4000001]);
        // mov x3,x4;ldxr;sub;cbnz 内部回边;stxr;失败重试;svc。
        // 有限轮次要求真正完成独占重试，不能以永远失败冒充正确。
        words[128..].copy_from_slice(&[0xaa0403e3, 0xc85f7c20, 0xd1000463, 0xb5ffffe3, 0xc8027c20, 0x35ffff62, 0xd4000001]);
        self.code(&words)?;
        self.map(alias, 4096, 3, CODE_FILE)?;
        let mut target = original.clone();
        target.pc = target_pc;
        target.regs[1] = DATA;
        target.regs[4] = 6;
        self.producer.publish(1, &target);
        let _ = self.bounded_result("预热独占内部回边")?;
        if !self.engine.probe_code_protection(alias + 512).0 {
            return Err("独占源码的写入别名未受保护".into());
        }
        let mut writer = original.clone();
        writer.regs[1] = alias + 512;
        let (state, _, _) = self.run(&writer);
        if state != SYSCALL { return Err("独占源码的同字节写入未完成".into()); }
        let checks = self.engine.probe_source_checks();
        let mut bytes = [0; 8];
        self.file.read_exact_at(&mut bytes, DATA_FILE).map_err(|e| e.to_string())?;
        self.producer.publish(1, &target);
        let (state, actual, _) = self.bounded_result("dirty 独占内部回边")?;
        let mut expected = target.clone();
        expected.regs[0] = u64::from_ne_bytes(bytes);
        expected.regs[2] = 0;
        expected.regs[3] = 0;
        expected.pc = target_pc + 28;
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected)
            || self.engine.probe_source_checks() <= checks {
            return Err(format!("dirty 独占内部回边未成功或现场错误: state={state}, {}", image_difference(&actual, &expected)));
        }
        // 同一个融合区域的内部回边长时间不经过块入口。外部直接
        // 改写 CBNZ 为 SVC，检查观察者暂停后能从内部逻辑 PC 重译。
        target.regs[4] = 1 << 62;
        self.producer.publish(1, &target);
        self.wait_taken(1)?;
        write(&self.file, CODE_FILE + 512 + 12, &0xd4000001u32.to_ne_bytes())?;
        let (state, actual, _) = self.bounded_result("改写 dirty 独占内部回边")?;
        if state != SYSCALL || actual.pc != target_pc + 16
            || actual.regs[0] != expected.regs[0] || actual.regs[1] != DATA
            || actual.regs[4] != target.regs[4] || actual.vectors != target.vectors
            || actual.tpidr != target.tpidr || actual.sp != target.sp {
            return Err("dirty 独占内部回边改写的暂停、重译或现场失败".into());
        }
        if self.sender.call(libc::SYS_munmap as u64, [alias, 4096, 0, 0, 0, 0]) != 0 {
            return Err("dirty 独占内部回边的别名解除失败".into());
        }
        Ok(())
    }

    fn interrupt_context(&self, id: u32) -> Result<(), String> {
        let handle = self.producer.interrupt(id);
        let tid = self.tids.get(handle as usize).copied().unwrap_or(0);
        if tid <= 0 {
            return Err(format!("上下文 {id} 没有已登记的执行线程: handle={handle}"));
        }
        let result = sys::syscall(
            libc::SYS_tgkill as u64,
            [sys::pid() as u64, tid as u64, libc::SIGCHLD as u64, 0, 0, 0],
        );
        if result != 0 {
            return Err(format!("上下文 {id} 中断投递返回 {result}"));
        }
        Ok(())
    }

    fn wait_taken(&self, id: u32) -> Result<u32, String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let handle = self.producer.thread_id(id);
            if handle != INVALID_THREAD && self.engine.probe_in_guest(handle) {
                std::thread::sleep(Duration::from_millis(1));
                if self.producer.thread_id(id) == handle && self.engine.probe_in_guest(handle) {
                    return Ok(handle);
                }
            }
            std::thread::yield_now();
        }
        Err(format!("上下文 {id} 未被执行线程领取"))
    }

    fn check_migration(&mut self, original: &GuestImage) -> Result<(), String> {
        // 两条线程的协议区都按 Bootstrap 布局建立,不造替代调度队列。
        self.map_anon((1 << 47) + 32768 + 2 * 32768, 32768)?;
        self.tids[2] = self.engine.create_thread(2).map_err(|e| e.to_string())?;
        self.engine.start_thread(2).map_err(|e| e.to_string())?;
        let mut code = vec![0xd503201f; 65];
        code[0] = 0xd4000001;
        code[64] = 0x14000000;
        self.code(&code)?;
        let mut first = original.clone();
        first.pc = CODE + 256;
        let mut second = first.clone();
        second.regs[19] ^= 0x1234;
        second.tpidr ^= 0x4321;
        self.producer.publish(1, &first);
        let owner = self.wait_taken(1)?;
        self.producer.publish(2, &second);
        let other = self.wait_taken(2)?;
        if owner == other {
            return Err("两个同时自旋的上下文没有使用两条执行线程".into());
        }
        self.interrupt_context(1)?;
        let (state, mut saved, _) = self.producer.wait(1);
        if state != FAULT
            || saved.regs != first.regs
            || saved.vectors != first.vectors
            || saved.tpidr != first.tpidr
        {
            return Err("迁移前的完整现场交接失败".into());
        }
        // 第三个自旋上下文占住原线程。释放另一线程后,任务 1 的下一次
        // 交付只能迁到另一条真实原生线程。
        self.producer.publish(3, &first);
        if self.wait_taken(3)? != owner {
            return Err("迁移探针未占住原执行线程".into());
        }
        self.interrupt_context(2)?;
        let _ = self.producer.wait(2);
        saved.pc = CODE;
        self.producer.publish(1, &saved);
        let (state, actual, _) = self.producer.wait(1);
        if state != SYSCALL
            || self.producer.last_thread_id(1) != other
            || actual.pc != CODE + 4
            || actual.regs != saved.regs
            || actual.sp != saved.sp
            || actual.vectors != saved.vectors
            || actual.tpidr != saved.tpidr
            || actual.pstate & 0xf1000000 != saved.pstate & 0xf1000000
        {
            return Err("跨原生线程迁移后的完整现场不一致".into());
        }
        self.interrupt_context(3)?;
        let _ = self.producer.wait(3);
        Ok(())
    }

    fn check_stop_running(&self, original: &GuestImage) -> Result<u128, String> {
        // migration 已启动两条真实线程。两任务都在零 syscall 循环
        // 内持有执行读闸时停止,不能只验证队列里空闲线程的唤醒。
        self.producer.publish(1, original);
        self.producer.publish(2, original);
        let first = self.wait_taken(1)?;
        let second = self.wait_taken(2)?;
        if first == second {
            return Err("停止检查没有占用两条原生线程".into());
        }
        let start = Instant::now();
        let together = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| { together.wait(); self.engine.stop(); });
            together.wait();
            self.engine.stop();
        });
        let elapsed = start.elapsed().as_nanos();
        if self.engine.probe_in_guest(first)
            || self.engine.probe_in_guest(second)
            || !matches!(self.engine.create_thread(0), Err(EngineError::Stopped))
            || !matches!(self.engine.start_thread(1), Err(EngineError::Stopped))
        {
            return Err("停止返回后执行线程仍运行或允许重新启动".into());
        }
        Ok(elapsed)
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.engine.stop();
    }
}

pub fn run(directory: &str) -> Result<String, String> {
    run_with_writer(directory, None)
}

pub fn run_with_writer(directory: &str, mut remote: Option<&mut CodeWriter<'_>>) -> Result<String, String> {
    sys::NativeReadProbe::run().map_err(|error| format!("native source reads: {error}"))?;
    let cross_process = remote.is_some();
    let mut local_write = |file: &File, offset: u64, bytes: &[u8]| file.write_all_at(bytes, offset).map_err(|e| e.to_string());
    // Android 应用的 stderr 不保证进入 logcat，保留 panic 位置和栈。
    static PANIC_LOG: std::sync::Once = std::sync::Once::new();
    PANIC_LOG.call_once(|| std::panic::set_hook(Box::new(|info| {
        log::error!("{info}\n{}", std::backtrace::Backtrace::force_capture());
    })));
    let mut harness = Harness::new(directory)?;
    let mut original = GuestImage::default();
    for (index, value) in original.regs.iter_mut().enumerate() {
        *value = 0x11000000 + index as u64;
    }
    for (index, value) in original.vectors.iter_mut().enumerate() {
        *value = [index as u8 + 1; 16];
    }
    original.pc = CODE;
    original.sp = STACK + 4096;
    original.tpidr = 0x123456789abc;
    original.pstate = 0xa0000000;
    log::info!("check=fd_order");
    harness.check_fd_order(&original)?;
    log::info!("check=fd_interrupt");
    harness.check_fd_interrupt()?;
    log::info!("check=syscall_resume");
    harness.check_syscall_resume(&original)?;
    log::info!("check=syscall_handoff");
    harness.check_syscall_handoff(&original)?;
    log::info!("check=unnotified_source");
    harness.check_unnotified_source(&original)?;
    log::info!("check=instruction_sync");
    harness.check_instruction_sync(&original, &mut local_write)?;
    if let Some(writer) = remote.as_deref_mut() {
        log::info!("check=cross_process_instruction_sync");
        harness.check_instruction_sync(&original, writer)?;
    }
    log::info!("check=running_source");
    harness.check_running_source(&original, &mut local_write)?;
    if let Some(writer) = remote.as_deref_mut() {
        log::info!("check=cross_process_running_source");
        harness.check_running_source(&original, writer)?;
    }
    log::info!("check=guest_code_store");
    harness.check_guest_code_store(&original)?;
    log::info!("check=dirty_exclusive_backedge");
    harness.check_dirty_exclusive_backedge(&original, &mut local_write)?;
    if let Some(writer) = remote.as_deref_mut() {
        log::info!("check=cross_process_dirty_exclusive_backedge");
        harness.check_dirty_exclusive_backedge(&original, writer)?;
    }
    log::info!("check=exclusive_tls_pressure");
    harness.check_exclusive_tls_pressure(&original)?;
    harness.check_sp_destination_pin(&original)?;
    harness.check_general_exclusive(&original)?;
    log::info!("check=indirect_fetch_faults");
    harness.check_indirect_fetch_faults(&original)?;
    log::info!("check=full_state");
    harness.code(&[0xd4000001])?;
    let (state, image, _) = harness.run(&original);
    if state != SYSCALL
        || image.regs != original.regs
        || image.sp != original.sp
        || image.pc != CODE + 4
        || image.tpidr != original.tpidr
        || image.vectors != original.vectors
        || image.pstate & 0xf0000000 != original.pstate
    {
        return Err(format!(
            "完整现场不一致: state={state} regs={} sp={} pc={} fp={}",
            image.regs == original.regs,
            image.sp,
            image.pc,
            image.vectors == original.vectors
        ));
    }
    if sys::hardware_capabilities() & (1 << 24) != 0 {
        let mut dit = original.clone();
        dit.pstate |= 1 << 24;
        harness.code(&[0xd53b42a0, 0xd4000001])?; // mrs x0,DIT;svc
        let (state, image, _) = harness.run(&dit);
        if state != SYSCALL || image.regs[0] != 1 << 24 || image.pstate & (1 << 24) == 0 {
            return Err("DIT 入口恢复或 syscall 保存不一致".into());
        }
        harness.code(&[0xd51b42bf, 0xd4000001])?; // msr DIT,xzr;svc
        let (state, image, _) = harness.run(&dit);
        if state != SYSCALL || image.pstate & (1 << 24) != 0 {
            return Err("guest 清除 DIT 未写回 PSTATE".into());
        }
    }
    // 静态出口在窗口外时也必须交回 guest 取指异常,不能在发布
    // radix 槽或装载同字节磁盘缓存时把 worker 终止。
    harness.code(&[0x17ffbfff])?; // 从 CODE 向后跳到 u64::MAX-3。
    let (state, image, info) = harness.run(&original);
    if state != FAULT
        || image.pc != u64::MAX - 3
        || image.regs != original.regs
        || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
        || u64::from_ne_bytes(info[16..24].try_into().unwrap()) != image.pc
    {
        return Err("静态窗口外跳转没有返回完整 guest 取指现场".into());
    }
    let (_, capacity) = harness.engine.probe_window();
    harness
        .file
        .write_all_at(&0x94000001u32.to_ne_bytes(), CODE_FILE + 4092)
        .map_err(|e| e.to_string())?;
    harness.map(capacity - 4096, 4096, 5, CODE_FILE)?;
    let mut edge = original.clone();
    edge.pc = capacity - 4;
    let (state, image, info) = harness.run(&edge);
    let mut expected_regs = edge.regs;
    expected_regs[30] = capacity;
    if state != FAULT
        || image.pc != capacity
        || image.regs != expected_regs
        || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
    {
        return Err("窗口末尾 BL 的取指错误或逻辑返回地址不一致".into());
    }
    harness.code(&[0xd53bd040, 0xd51bd041, 0xd53bd042, 0xd4000001])?;
    let (state, image, _) = harness.run(&original);
    if state != SYSCALL
        || image.regs[0] != original.tpidr
        || image.regs[2] != original.regs[1]
        || image.tpidr != original.regs[1]
    {
        return Err("TPIDR 虚拟化不一致".into());
    }
    harness
        .file
        .write_all_at(&41u64.to_ne_bytes(), DATA_FILE)
        .map_err(|e| e.to_string())?;
    let mut memory = original.clone();
    memory.regs[1] = DATA;
    harness.code(&[0xf9400020, 0x91000400, 0xf9000020, 0xd4000001])?;
    let (state, image, _) = harness.run(&memory);
    let mut value = [0; 8];
    harness
        .file
        .read_exact_at(&mut value, DATA_FILE)
        .map_err(|e| e.to_string())?;
    if state != SYSCALL || image.regs[0] != 42 || u64::from_ne_bytes(value) != 42 {
        return Err("固定低地址访存不一致".into());
    }
    // 同一 backing 上比较原生和 DBT 结果,各轮先重置输入,覆盖写回
    // 与 SIMD。原生输入仅把地址寄存器偏置,输出再还原逻辑地址。
    let (base, capacity) = harness.engine.probe_window();
    for words in [
        vec![0xf9400020],
        vec![0xf8627820],
        vec![0xf8408c20],
        vec![0x3dc00820],
        vec![0xa9410820],
    ] {
        let input_bytes: Vec<u8> = (0..4096).map(|index| (index % 251) as u8).collect();
        harness
            .file
            .write_all_at(&input_bytes, DATA_FILE)
            .map_err(|e| e.to_string())?;
        let mut input = original.clone();
        input.regs[1] = DATA;
        input.regs[2] = 0;
        let mut native_input = input.clone();
        native_input.regs[1] += base.0;
        let mut expected = crate::reference::run(native_input, words.clone(), base, capacity)?;
        expected.regs[1] = expected.regs[1].wrapping_sub(base.0);
        harness
            .file
            .write_all_at(&input_bytes, DATA_FILE)
            .map_err(|e| e.to_string())?;
        let mut translated = words.clone();
        translated.push(0xd4000001);
        harness.code(&translated)?;
        let (state, actual, _) = harness.run(&input);
        if state != SYSCALL
            || actual.regs != expected.regs
            || actual.sp != expected.sp
            || actual.vectors != expected.vectors
            || actual.pstate & 0xf0000000 != expected.pstate & 0xf0000000
            || actual.fpsr != expected.fpsr
            || actual.fpcr != expected.fpcr
        {
            return Err(format!("原生差分不一致: {words:08x?}"));
        }
    }
    let differential = matrix::run(&harness, &original)?;
    harness.check_migration(&original)?;
    harness.code(&[0xf81f8fe0, 0xd4000001])?;
    let mut guard = original.clone();
    guard.sp = STACK;
    let (state, image, info) = harness.run(&guard);
    if state != FAULT
        || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
        || image.pc != CODE
        || image.sp != STACK
        || image.regs != guard.regs
        || image.vectors != guard.vectors
    {
        return Err("栈边界故障现场不一致".into());
    }
    harness.code(&[0x14000000])?;
    harness.producer.publish(1, &original);
    let start = Instant::now();
    loop {
        let id = harness.producer.thread_id(1);
        if id != INVALID_THREAD {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err("自旋未被执行线程领取".into());
        }
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(10));
    let start = Instant::now();
    harness.interrupt_context(1)?;
    let (state, image, info) = harness.producer.wait(1);
    let interrupt_ns = start.elapsed().as_nanos();
    if state != FAULT
        || image.pc != CODE
        || image.regs != original.regs
        || image.vectors != original.vectors
        || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGCHLD
    {
        return Err("零 syscall 中断现场不一致".into());
    }
    let stop_ns = harness.check_stop_running(&original)?;
    Ok(format!(
        "{{\"result\":\"PASS\",\"capacity\":{},\"publication_mode\":\"{}\",\"differential_cases\":{},\"unavailable_cases\":{:?},\"interrupt_ns\":{},\"stop_ns\":{},\"cross_process_write\":{},\"checks\":[\"fd_order\",\"fd_interrupt\",\"syscall_resume\",\"syscall_handoff\",\"unnotified_source\",\"instruction_sync\",\"running_source\",\"guest_code_store\",\"dirty_exclusive_backedge\",\"exclusive_tls_pressure\",\"exclusive_dynamic\",\"exclusive_cross_page\",\"exclusive_dynamic_cross_page\",\"exclusive_all_gpr_and_q\",\"indirect_fetch_faults\",\"full_state\",\"fetch_fault\",\"tpidr\",\"low_mapping\",\"migration\",\"publication_signal_sync\",\"stack_fault\",\"remap\",\"interrupt\",\"stop_running\"]}}",
        harness.engine.ready().capacity,
        harness.engine.probe_publication_mode(),
        differential.cases,
        differential.unavailable,
        interrupt_ns,
        stop_ns,
        cross_process
    ))
}
