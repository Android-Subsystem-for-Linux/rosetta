//! 使用产品 Engine、原版 sysmsg 与 syscall 页的执行级探针。
mod algorithms;
mod box64;
mod branches;
mod cache;
mod matrix;
use a64shim::{
    abi::{
        GuestImage,
        shm::{
            CONTEXT_BYTES, FAULT, INVALID_THREAD, Producer, QUEUE_BYTES, Region, SYSCALL,
            SyscallMessage,
        },
    },
    runtime::{
        bootstrap::Bootstrap,
        engine::{Engine, EngineError},
        sys,
    },
};
use algorithms::AlgorithmPerformance;
use box64::Box64Performance;
use branches::BranchPerformance;
use cache::CachePerformance;
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use std::{
    fs::File,
    os::{
        fd::{AsRawFd, IntoRawFd, OwnedFd},
        unix::fs::FileExt,
    },
    sync::Arc,
    time::{Duration, Instant},
};

const CODE: u64 = 0x10000;
const STACK: u64 = 0x800000;
const DATA: u64 = 2 << 30;
const CODE_FILE: u64 = 22 << 20;
const DATA_FILE: u64 = 23 << 20;
const STACK_FILE: u64 = 24 << 20;
const QUEUE_FILE: u64 = 0;
const CONTEXT_FILE: u64 = 1 << 20;
const SYSCALL_FILE: u64 = 20 << 20;

pub type CodeWriter<'a> = dyn FnMut(&File, u64, &[u8]) -> Result<(), String> + 'a;

fn image_difference(actual: &GuestImage, expected: &GuestImage) -> String {
    let regs: Vec<_> = actual
        .regs
        .iter()
        .zip(&expected.regs)
        .enumerate()
        .filter(|(_, (a, e))| a != e)
        .map(|(n, (a, e))| format!("x{n}={a:#x}/{e:#x}"))
        .collect();
    let vectors: Vec<_> = actual
        .vectors
        .iter()
        .zip(&expected.vectors)
        .enumerate()
        .filter(|(_, (a, e))| a != e)
        .map(|(n, _)| n)
        .collect();
    format!(
        "regs={regs:?}, Q={vectors:?}, pc={:#x}/{:#x}, sp={:#x}/{:#x}, tls={:#x}/{:#x}, pstate={:#x}/{:#x}, fpsr={:#x}/{:#x}, fpcr={:#x}/{:#x}",
        actual.pc,
        expected.pc,
        actual.sp,
        expected.sp,
        actual.tpidr,
        expected.tpidr,
        actual.pstate,
        expected.pstate,
        actual.fpsr,
        expected.fpsr,
        actual.fpcr,
        expected.fpcr
    )
}

struct Harness {
    engine: Arc<Engine>,
    file: File,
    sender: SyscallMessage,
    producer: Producer,
    tids: [i32; 3],
    interrupts: [Option<OwnedFd>; 3],
}
impl Harness {
    fn check_fp_writeback(&self, original: &GuestImage) -> Result<(), String> {
        for (reg, control, value) in [
            (0_usize, true, 1_u64 << 24),
            (17, true, 1 << 24),
            (0, false, 1),
            (17, false, 1),
        ] {
            let word = if control { 0xd51b4400 } else { 0xd51b4420 } | reg as u32;
            self.code(&[word, 0xd4000001])?;
            let mut input = original.clone();
            input.regs[reg] = value;
            let mut expected = input.clone();
            expected.pc = CODE + 8;
            if control {
                expected.fpcr = value as u32;
            } else {
                expected.fpsr = value as u32;
            }
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "FP control writeback failed: {}",
                    image_difference(&actual, &expected)
                ));
            }
            self.code(&[0xd4000001, word, 0xd4000001])?;
            let mut warm = input.clone();
            warm.pc = CODE + 4;
            if self.run(&warm).0 != SYSCALL {
                return Err("FP handoff warmup failed".into());
            }
            let (state, waiting, _) = self.run(&input);
            if state != SYSCALL || waiting.pc != CODE + 4 {
                return Err("FP handoff initial SVC failed".into());
            }
            let before = self.engine.probe_syscall_paths().0;
            let (state, actual, _) = self.run(&waiting);
            let mut expected = waiting;
            expected.pc = CODE + 12;
            if control {
                expected.fpcr = value as u32;
            } else {
                expected.fpsr = value as u32;
            }
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || self.engine.probe_syscall_paths().0 <= before
            {
                return Err(format!(
                    "FP control update after native handoff failed: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        self.code(&[0xd4000001, 0x6e201c00, 0xd4000001])?;
        let mut warm = original.clone();
        warm.pc = CODE + 4;
        if self.run(&warm).0 != SYSCALL {
            return Err("FP vector handoff warmup failed".into());
        }
        let (state, waiting, _) = self.run(original);
        if state != SYSCALL || waiting.pc != CODE + 4 {
            return Err("FP vector handoff first SVC failed".into());
        }
        let before = self.engine.probe_syscall_paths().0;
        let (state, actual, _) = self.run(&waiting);
        let mut expected = waiting;
        expected.pc = CODE + 12;
        expected.vectors[0] = [0; 16];
        if state != SYSCALL
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || self.engine.probe_syscall_paths().0 <= before
        {
            return Err(format!(
                "FP vector update after native handoff failed: {}",
                image_difference(&actual, &expected)
            ));
        }
        self.code(&[0xd53b4400, 0xd53b4421, 0xd4000001])?;
        let mut input = original.clone();
        input.fpcr = 0x80000000;
        input.fpsr = 0x80000000;
        let (state, actual, _) = self.run(&input);
        let mut expected = input.clone();
        expected.pc = CODE + 12;
        expected.regs[0] = actual.regs[0];
        expected.regs[1] = actual.regs[1];
        expected.fpcr = actual.regs[0] as u32;
        expected.fpsr = actual.regs[1] as u32;
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "FP input canonicalization failed: {}",
                image_difference(&actual, &expected)
            ));
        }
        self.code(&[
            0x14000004, 0xd4000001, 0xd503201f, 0xd503201f, 0x6e201c00, 0x17fffffc,
        ])?;
        for pc in [CODE + 16, CODE, CODE] {
            let mut input = original.clone();
            input.pc = pc;
            let mut expected = input.clone();
            expected.pc = CODE + 8;
            expected.vectors[0] = [0; 16];
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "cross-block FP writeback failed: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        eprintln!("PASS fp_writeback clean_context control_writes cold_and_raw_link full_context");
        Ok(())
    }

    fn check_mapped_loop_interrupt(&self, original: &GuestImage) -> Result<(), String> {
        // 两个地址基址：x3仅作写回读取，x5发布已执行标记。
        // 稀疏memfd提供有界长流，不分配整段物理内存。
        ftruncate(&self.file, 128 << 20).map_err(|e| e.to_string())?;
        self.map(DATA, 64 << 20, 3, 64 << 20)?;
        self.map(DATA - 4096, 4096, 3, DATA_FILE)?;
        self.file
            .write_all_at(&0_u64.to_le_bytes(), DATA_FILE)
            .map_err(|e| e.to_string())?;
        self.code(&[0xf8408460, 0xf90000a1, 0xf1000421, 0x54ffffa1, 0xd4000001])?;
        let mut input = original.clone();
        input.regs[1] = u64::MAX;
        input.regs[3] = DATA;
        input.regs[5] = DATA - 4096;
        self.producer.publish(1, &input);
        self.wait_taken(1)?;
        let deadline = Instant::now();
        loop {
            let mut marker = [0_u8; 8];
            self.file
                .read_exact_at(&mut marker, DATA_FILE)
                .map_err(|e| e.to_string())?;
            if u64::from_le_bytes(marker) != 0 {
                break;
            }
            if deadline.elapsed() > Duration::from_secs(1) {
                return Err("映射写回循环未发布执行标记".into());
            }
            std::thread::yield_now();
        }
        self.interrupt_context(1)?;
        let (state, actual, info) = self.bounded_result("映射写回循环中断")?;
        let progressed = actual.regs[3]
            .checked_sub(DATA)
            .filter(|bytes| bytes % 8 == 0)
            .ok_or("写回循环没有还原逻辑指针")?
            / 8;
        let mut expected = input;
        expected.pc = CODE;
        expected.regs[0] = 0;
        expected.regs[1] = u64::MAX - progressed;
        expected.regs[3] = DATA + progressed * 8;
        expected.pstate = 0xa0000000;
        if state != FAULT
            || progressed == 0
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGCHLD
        {
            return Err(format!(
                "映射写回循环中断现场: {}",
                image_difference(&actual, &expected)
            ));
        }
        if self.sender.call(
            libc::SYS_munmap as u64,
            [DATA - 4096, (64 << 20) + 4096, 0, 0, 0, 0],
        ) != 0
        {
            return Err("映射循环夹具回收失败".into());
        }
        self.map(DATA, 4096, 3, DATA_FILE)?;
        eprintln!("PASS mapped_loop_interrupt progressed={progressed} full_context logical_base");
        Ok(())
    }

    fn check_literal_base(&self, original: &GuestImage) -> Result<(), String> {
        let build = |targets: &[u64], regs: &[u32]| {
            let mut words: Vec<_> = targets
                .iter()
                .zip(regs)
                .enumerate()
                .map(|(index, (target, reg))| {
                    let delta = (*target as i64 - (CODE + index as u64 * 4) as i64) / 4;
                    0x58000000 | ((delta as u32 & 0x7ffff) << 5) | reg
                })
                .collect();
            words.push(0xd4000001);
            words
        };
        let regs = [16, 17, 28, 0];
        let targets = [CODE + 32, CODE + 40, CODE + 48, CODE + 56];
        let mut words = build(&targets, &regs);
        words.resize(16, 0xd503201f);
        for (index, value) in [11_u64, 12, 13, 14].into_iter().enumerate() {
            words[8 + index * 2] = value as u32;
            words[9 + index * 2] = (value >> 32) as u32;
        }
        self.code(&words)?;
        let mut expected = original.clone();
        expected.pc = CODE + 20;
        for (reg, value) in regs.into_iter().zip([11, 12, 13, 14]) {
            expected.regs[reg as usize] = value;
        }
        let (state, actual, _) = self.run(original);
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "字面量基址完整现场: {}",
                image_difference(&actual, &expected)
            ));
        }
        let old = self.engine.probe_emission(CODE).ok_or("字面量入口未发布")?;
        // FD写入改变数据而不执行IC/ISB。只缓存地址，必须立即读到新值，
        // 且无需撤销代码；不得把RX页里的普通数据错误地常量折叠。
        for (index, value) in [21_u64, 22, 23, 24].into_iter().enumerate() {
            self.file
                .write_all_at(&value.to_le_bytes(), CODE_FILE + 32 + index as u64 * 8)
                .map_err(|e| e.to_string())?;
            expected.regs[regs[index] as usize] = value;
        }
        let (state, actual, _) = self.run(original);
        if state != SYSCALL
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || self
                .engine
                .probe_emission(CODE)
                .is_none_or(|current| !Arc::ptr_eq(&old, &current))
        {
            return Err("字面量数据写入后仍读旧值或无故重译".into());
        }
        let targets = [CODE + 64, CODE + 68, CODE + 68, CODE + 80, CODE + 96];
        let opcodes = [
            0x18000000_u32,
            0x98000011,
            0x5c00001c,
            0x9c000010,
            0x58000003,
        ];
        let mut mixed: Vec<_> = targets
            .iter()
            .zip(opcodes)
            .enumerate()
            .map(|(index, (target, opcode))| {
                opcode | ((((*target - (CODE + index as u64 * 4)) / 4) as u32) << 5)
            })
            .collect();
        mixed.push(0xd4000001);
        mixed.resize(28, 0);
        mixed[16] = 0x89abcdef;
        mixed[17] = u32::MAX;
        mixed[18] = 0x05060708;
        mixed[19] = 0x01020304;
        for (index, chunk) in (1_u8..=16)
            .collect::<Vec<_>>()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
        {
            mixed[20 + index] = u32::from_le_bytes(*chunk);
        }
        mixed[24] = 0x44332211;
        mixed[25] = 0x88776655;
        self.code(&mixed)?;
        let bytes: Vec<_> = mixed.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut expected = original.clone();
        expected.pc = CODE + 24;
        expected.regs[0] = 0x89abcdef;
        expected.regs[17] = u64::MAX;
        expected.regs[3] = 0x8877665544332211;
        expected.vectors[28] = [0; 16];
        expected.vectors[28][..8].copy_from_slice(&bytes[68..76]);
        expected.vectors[16].copy_from_slice(&bytes[80..96]);
        let (state, actual, _) = self.run(original);
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "字面量基址标量/符号/SIMD/非对齐差分: {}",
                image_difference(&actual, &expected)
            ));
        }
        if self
            .sender
            .call(libc::SYS_munmap as u64, [CODE + 4096, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("字面量故障页解除映射失败".into());
        }
        for early in [true, false] {
            let targets = if early {
                vec![CODE + 4096, CODE + 4104, CODE + 4112, CODE + 4120]
            } else {
                vec![
                    CODE + 4080,
                    CODE + 4088,
                    CODE + 4096,
                    CODE + 4104,
                    CODE + 4112,
                    CODE + 4120,
                ]
            };
            let registers = if early {
                vec![16, 17, 28, 0]
            } else {
                vec![16, 17, 28, 0, 1, 2]
            };
            self.code(&build(&targets, &registers))?;
            self.file
                .write_all_at(&31_u64.to_le_bytes(), CODE_FILE + 4080)
                .map_err(|e| e.to_string())?;
            self.file
                .write_all_at(&32_u64.to_le_bytes(), CODE_FILE + 4088)
                .map_err(|e| e.to_string())?;
            let mut expected = original.clone();
            expected.pc = CODE + if early { 0 } else { 8 };
            if !early {
                expected.regs[16] = 31;
                expected.regs[17] = 32;
            }
            let (state, actual, info) = self.run(original);
            if state != FAULT
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
                || u64::from_ne_bytes(info[16..24].try_into().unwrap()) != CODE + 4096
            {
                return Err(format!(
                    "字面量基址故障 early={early}: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        eprintln!("PASS literal_base live_fd_data no_recompile first_late_fault full_context");
        Ok(())
    }

    fn pin(cpu: usize, tid: i32) -> Result<(), String> {
        if cpu >= libc::CPU_SETSIZE {
            return Err("CPU 编号超出亲和性集合".into());
        }
        unsafe {
            let mut set: libc::cpu_set_t = core::mem::zeroed();
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(cpu, &mut set);
            if libc::sched_setaffinity(tid, core::mem::size_of_val(&set), &set) != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mut actual: libc::cpu_set_t = core::mem::zeroed();
            if libc::sched_getaffinity(tid, core::mem::size_of_val(&actual), &mut actual) != 0
                || libc::CPU_COUNT(&actual) != 1
                || !libc::CPU_ISSET(cpu, &actual)
                || libc::getpriority(libc::PRIO_PROCESS, tid as u32) != 0
            {
                return Err("实际 CPU 亲和性或 nice 与测量条件不符".into());
            }
        }
        Ok(())
    }

    fn cpu_ns(tid: i32) -> Result<u64, String> {
        // Linux CPUCLOCK_SCHED | CPUCLOCK_PERTHREAD_MASK，按实际TID读线程CPU时间。
        // 编码同固定上游 pkg/abi/linux/time.go；不用进程CPU时间冒充执行线程。
        let clock = (!tid).wrapping_shl(3) | 6;
        let mut value: libc::timespec = unsafe { core::mem::zeroed() };
        if unsafe { libc::clock_gettime(clock, &mut value) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64)
    }

    fn check_static_loop_region(&self, original: &GuestImage) -> Result<(), String> {
        let mut words = vec![
            0xf8408410, // LDR x16,[x0],#8.
            0x8b100231, // ADD x17,x17,x16.
            0xf1000421, // SUBS x1,x1,#1.
            0xb4000061, // CBZ x1,done.
            0x3607ff81, // TBZ x1,#0,head: multi-block backward edge.
            0x17fffffb, // B head.
            0xaa1103e0, // done: MOV x0,x17.
            0xd4000001,
        ];
        self.code(&words)?;
        self.file
            .write_all_at(
                &(1..=8_u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>(),
                DATA_FILE,
            )
            .map_err(|e| e.to_string())?;
        for count in [1_u64, 2, 3, 7, 8] {
            let mut input = original.clone();
            input.pc = CODE;
            input.sp = STACK + 4096;
            input.regs[0] = DATA;
            input.regs[1] = count;
            input.regs[17] = 0;
            let mut expected = input.clone();
            expected.pc = CODE + 32;
            expected.regs[0] = count * (count + 1) / 2;
            expected.regs[1] = 0;
            expected.regs[16] = count;
            expected.regs[17] = expected.regs[0];
            expected.pstate = 0x60000000;
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "静态循环{count}次: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        // 普通连边可带地址钉契约；另以 canonical 现场从回边入场，
        // 核对探针所查询的 canonical 发射物确实经过静态区域选型。
        let mut backedge = original.clone();
        backedge.pc = CODE + 16;
        backedge.sp = STACK + 4096;
        backedge.regs[0] = DATA + 8;
        backedge.regs[1] = 7;
        backedge.regs[16] = 1;
        backedge.regs[17] = 1;
        backedge.pstate = 0x20000000;
        let mut expected_backedge = backedge.clone();
        expected_backedge.pc = CODE + 32;
        expected_backedge.regs[0] = 36;
        expected_backedge.regs[1] = 0;
        expected_backedge.regs[16] = 8;
        expected_backedge.regs[17] = 36;
        expected_backedge.pstate = 0x60000000;
        let (state, actual, _) = self.run(&backedge);
        if state != SYSCALL
            || actual.regs != expected_backedge.regs
            || !actual.can_resume_same(&expected_backedge)
        {
            return Err(format!(
                "静态回边入口: {}",
                image_difference(&actual, &expected_backedge)
            ));
        }
        if self
            .engine
            .probe_emission(CODE + 16)
            .is_none_or(|emission| emission.tier != a64shim::translate::CodeTier::Region)
        {
            return Err("多块循环没有形成区域".into());
        }
        self.file
            .write_all_at(
                &[11_u64, 12]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect::<Vec<_>>(),
                DATA_FILE + 4096 - 16,
            )
            .map_err(|e| e.to_string())?;
        let mut input = original.clone();
        input.pc = CODE;
        input.sp = STACK + 4096;
        input.regs[0] = DATA + 4096 - 16;
        input.regs[1] = 4;
        input.regs[17] = 0;
        let mut expected = input.clone();
        expected.pc = CODE;
        expected.regs[0] = DATA + 4096;
        expected.regs[1] = 2;
        expected.regs[16] = 12;
        expected.regs[17] = 23;
        expected.pstate = 0x20000000;
        let (state, actual, info) = self.run(&input);
        if state != FAULT
            || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
        {
            return Err(format!(
                "静态循环故障现场: {}",
                image_difference(&actual, &expected)
            ));
        }
        words[1] = 0xcb100231; // Rewrite an auxiliary source used by the loop region.
        self.code(&words)?;
        input.regs[0] = DATA;
        input.regs[1] = 8;
        let (state, actual, _) = self.run(&input);
        if state != SYSCALL || actual.regs[0] != 0_u64.wrapping_sub(36) {
            return Err("静态循环区域复用了改写前的辅助源码".into());
        }
        eprintln!("PASS static_loop_region odd_even full_context precise_fault rewritten_source");
        Ok(())
    }

    fn check_region_self_loop(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, SourceRange, block},
        };
        let function = [
            0xaa1f03e0, 0xaa1303e1, 0xf8408462, 0x8b020000, 0xf1000421, 0x54ffffa1, 0xd65f03c0,
        ];
        let mut words = vec![0xd503201f; 39];
        words[..2].copy_from_slice(&[0x94000020, 0xd4000001]);
        words[32..].copy_from_slice(&function);
        self.code(&words)?;
        let sources = [
            SourceRange::new(GuestPc(CODE + 128), function.to_vec()),
            SourceRange::new(GuestPc(CODE + 4), vec![0xd4000001]),
        ];
        let block::RegionCompilation::Ready(emission) = block::compile_region(
            GuestPc(CODE),
            &words[..1],
            &sources,
            a64shim::translate::block::RegionGoal::Trace(None),
            EntryContract::canonical(None),
            Geometry::for_capacity(self.engine.ready().capacity).map_err(|e| e.to_string())?,
            false,
        )
        .map_err(|e| e.to_string())?
        else {
            return Err("循环区域未生成".into());
        };
        self.engine
            .probe_publication(vec![*emission], true, || Ok(()))
            .map_err(|e| e.to_string())?;
        self.file
            .write_all_at(
                &(1..=64_u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>(),
                DATA_FILE,
            )
            .map_err(|e| e.to_string())?;
        for count in 1..=33_u64 {
            let mut input = original.clone();
            input.pc = CODE;
            input.sp = STACK + 4096;
            input.regs[3] = DATA;
            input.regs[19] = count;
            let mut expected = input.clone();
            expected.regs[0] = count * (count + 1) / 2;
            expected.regs[1] = 0;
            expected.regs[2] = count;
            expected.regs[3] += count * 8;
            expected.regs[30] = CODE + 4;
            expected.pc = CODE + 8;
            expected.pstate = 0x60000000;
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "循环{count}次退出错误: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        self.file
            .write_all_at(
                &(1..=32_u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>(),
                DATA_FILE + 4096 - 256,
            )
            .map_err(|e| e.to_string())?;
        for count in 2..=33_u64 {
            let completed = count - 1;
            let offset = 4096 - completed * 8;
            let sum = (33 - completed + 32) * completed / 2;
            let mut input = original.clone();
            input.pc = CODE;
            input.sp = STACK + 4096;
            input.regs[3] = DATA + offset;
            input.regs[19] = count;
            let mut expected = input.clone();
            expected.regs[0] = sum;
            expected.regs[1] = 1;
            expected.regs[2] = 32;
            expected.regs[3] = DATA + 4096;
            expected.regs[30] = CODE + 4;
            expected.pc = CODE + 136;
            expected.pstate = 0x20000000;
            let (state, actual, info) = self.run(&input);
            if state != FAULT
                || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "循环第{}份故障现场错误: {}",
                    count - 1,
                    image_difference(&actual, &expected)
                ));
            }
        }
        eprintln!("PASS region_self_loop odd_even_internal_exit every_unrolled_fault full_context");
        Ok(())
    }

    fn new(_directory: &str) -> Result<Self, String> {
        Self::create(None)
    }
    fn create(data_dir: Option<std::path::PathBuf>) -> Result<Self, String> {
        let file =
            File::from(memfd_create(c"dbt-probe", MemfdFlags::CLOEXEC).map_err(|e| e.to_string())?);
        ftruncate(&file, 32 << 20).map_err(|e| e.to_string())?;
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
            memory_descriptor_id: 1,
            deep_sleep_ticks: 480,
            maximum_threads: 3,
            hwcap1: sys::hardware_capabilities(),
            hwcap2: 0,
            thread_priority: 0,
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
        let fds = vec![file.try_clone().map_err(|e| e.to_string())?.into_raw_fd()];
        let engine = Engine::attach(config, fds, data_dir).map_err(|e| {
            log::error!(
                "attach 失败: {e}; native maps:\n{}",
                std::fs::read_to_string("/proc/self/maps").unwrap_or_default()
            );
            e.to_string()
        })?;
        // 保留发送端引用直到引擎停止,禁止把提前关 FD 当作死亡。
        let mut result = Self {
            engine,
            file,
            sender,
            producer,
            tids: [0; 3],
            interrupts: [None, None, None],
        };
        result.map(config.context_queue, 36864, 3, QUEUE_FILE)?;
        result.map(config.context_region, CONTEXT_BYTES as u64, 3, CONTEXT_FILE)?;
        result.map_anon(config.spinning_queue, 4096)?;
        result.map_anon(config.sysmsg_stack + 32768, 32768)?;
        result.map(CODE, 4096, 5, CODE_FILE)?;
        result.map(DATA, 4096, 3, DATA_FILE)?;
        result.map(STACK, 4096, 3, STACK_FILE)?;
        result.create_executor(1)?;
        result.engine.start_thread(1).map_err(|e| e.to_string())?;
        Ok(result)
    }
    fn check_return_revalidation(&self) -> Result<(), String> {
        let before = self.engine.probe_syscall_paths().0;
        let mut words: Vec<u32> = vec![0xd503201f; 2048];
        words[..5].copy_from_slice(&[0x94000400, 0x91000400, 0xf1000421, 0x54ffffa1, 0xd4000001]);
        words[1024] = 0xd4000001;
        words[1025] = 0xd65f03c0;
        self.file
            .write_all_at(
                &words
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .collect::<Vec<_>>(),
                CODE_FILE,
            )
            .map_err(|e| e.to_string())?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        let mut image = GuestImage {
            pc: CODE,
            sp: STACK + 4096,
            ..Default::default()
        };
        image.regs[1] = 3;
        for expected in [0, 1] {
            let (state, next, _) = self.run(&image);
            if state != SYSCALL || next.pc != CODE + 4100 || next.regs[0] != expected {
                return Err("return hint warmup changed guest state".into());
            }
            image = next;
        }
        // Leave the callee and its resumable RET unchanged. Replace only the
        // caller page while a prepared return entry is held by the same task.
        words[1] = 0x91001c00;
        self.file
            .write_all_at(
                &words[..1024]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .collect::<Vec<_>>(),
                CODE_FILE,
            )
            .map_err(|e| e.to_string())?;
        self.map(CODE, 4096, 5, CODE_FILE)?;
        let (state, next, _) = self.run(&image);
        if state != SYSCALL || next.pc != CODE + 4100 || next.regs[0] != 8 {
            return Err("return hint reused the old caller after remap".into());
        }
        let (state, next, _) = self.run(&next);
        if state != SYSCALL || next.pc != CODE + 20 || next.regs[0] != 15 || next.regs[1] != 0 {
            return Err("changed return continuation produced wrong result".into());
        }
        if self.engine.probe_syscall_paths().0 - before < 2 {
            return Err("return remap did not exercise same-context resume".into());
        }
        Ok(())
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

    fn check_syscall_resume(&self, original: &GuestImage) -> Result<(), String> {
        self.code(&[0xd4000001; 16])?;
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
        type ImageChange = (&'static str, fn(&mut GuestImage));
        let changes: &[ImageChange] = &[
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
            0xc8027c20, 0x35fffba2, // cbnz w2,ldxr (-35 instructions)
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
        if state != SYSCALL || !actual.can_resume_same(&expected) || actual.regs[0] != value {
            return Err(format!(
                "独占区域的全 GPR 压力、虚拟 TLS 或 Q 保存失败: state={state}, {}",
                image_difference(&actual, &expected)
            ));
        }
        self.code(&[
            0xc85f7c20, 0xaa0103e3, 0xd53bd044, 0xc8027c60, 0x35ffff82, 0xaa1f03e3, 0xd4000001,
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
            return Err(format!(
                "独占区间的换基址、只读 TLS 或临时 GPR 原值失败: state={state}, {}",
                image_difference(&actual, &expected)
            ));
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
        self.file
            .write_all_at(&0xd2800040u32.to_ne_bytes(), CODE_FILE + 4)
            .map_err(|e| e.to_string())?;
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
        self.file
            .write_all_at(&17u64.to_ne_bytes(), DATA_FILE)
            .map_err(|e| e.to_string())?;
        self.file
            .write_all_at(&29u64.to_ne_bytes(), DATA_FILE + 8)
            .map_err(|e| e.to_string())?;
        self.code(&[
            0xf9400001, 0x14000001, 0xf9000be2, 0xf9400be0, 0xf9400003, 0xd4000001,
        ])?;
        let mut input = original.clone();
        input.regs[0] = DATA;
        input.regs[2] = DATA + 8;
        input.sp -= 32; // 原始 SP 是已映射页的顶端。
        let (state, actual, _) = self.run(&input);
        let mut expected = input.clone();
        expected.regs[0] = DATA + 8;
        expected.regs[1] = 17;
        expected.regs[3] = 29;
        expected.pc = CODE + 24;
        if state != SYSCALL
            || !actual.can_resume_same(&expected)
            || actual.regs[0] != expected.regs[0]
        {
            return Err(format!(
                "SP load reused inherited pin: {}",
                image_difference(&actual, &expected)
            ));
        }
        Ok(())
    }

    fn check_loop_budget(&self, original: &GuestImage) -> Result<(), String> {
        const SPAN: usize = 1536;
        const ADDS: u64 = (SPAN - 2) as u64;
        let mut words = vec![0x91000400_u32; SPAN + 1];
        words[SPAN - 2] = 0xf1000421;
        words[SPAN - 1] = 0x54000001 | ((-(SPAN as i32 - 1) as u32 & 0x7ffff) << 5);
        words[SPAN] = 0xd4000001;
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.file
            .write_all_at(&bytes, CODE_FILE)
            .map_err(|e| e.to_string())?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        // 普通执行端通常只取256条；直接编译接口也必须独立满足预算。
        let emission = a64shim::translate::block::compile(
            a64shim::abi::GuestPc(CODE),
            &words[..SPAN],
            a64shim::translate::EntryContract::canonical(None),
            a64shim::arena::table::Geometry::for_capacity(self.engine.ready().capacity)
                .map_err(str::to_owned)?,
        )
        .map_err(|e| e.to_string())?;
        self.engine
            .probe_publication(vec![emission], true, || Ok(()))?;
        let mut input = original.clone();
        input.regs[1] = 17;
        input.pstate = 0x20000000;
        self.producer.publish(1, &input);
        let (state, actual, _) = self.bounded_result("长循环预算进展")?;
        let mut expected = input.clone();
        expected.regs[0] += 17 * ADDS;
        expected.regs[1] = 0;
        expected.pc = CODE + words.len() as u64 * 4;
        expected.pstate = 0x60000000;
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "长循环完整现场错误: {}",
                image_difference(&actual, &expected)
            ));
        }
        let emission = self.engine.probe_emission(CODE).ok_or("长循环没有发射物")?;
        let pending = 0xb9400000 | ((a64shim::abi::engine::PENDING / 4) << 10) | (28 << 5) | 17;
        if emission.instruction_budget != SPAN as u32
            || emission
                .code
                .iter()
                .filter(|word| **word == pending)
                .count()
                != 3
        {
            return Err(format!("长循环展开超预算: {}", emission.instruction_budget));
        }
        // 核对实际发射的全部guest加法；引擎的私有寄存器不占x0。
        if emission
            .code
            .iter()
            .filter(|word| **word == 0x91000400)
            .count()
            != SPAN - 2
        {
            return Err("长循环guest加法发射数量错误".into());
        }
        input.regs[1] = 1_000_000_000;
        self.producer.publish(1, &input);
        self.wait_taken(1)?;
        self.interrupt_context(1)?;
        let (state, actual, info) = self.bounded_result("长循环预算中断")?;
        let completed = input.regs[1]
            .checked_sub(actual.regs[1])
            .ok_or("长循环计数倒退")?;
        let mut expected = input;
        expected.pc = actual.pc;
        expected.regs[0] += completed * ADDS + if actual.pc == CODE + 4096 { 1024 } else { 0 };
        expected.regs[1] -= completed;
        if state != FAULT
            || completed == 0
            || ![CODE, CODE + 4096].contains(&actual.pc)
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGCHLD
        {
            return Err(format!(
                "长循环中断现场错误: {}",
                image_difference(&actual, &expected)
            ));
        }
        eprintln!(
            "PASS loop_poll_budget words={SPAN} copies=1 completed={completed} full_context guest_adds={ADDS}"
        );
        if self
            .sender
            .call(libc::SYS_munmap as u64, [CODE + 4096, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("长循环额外映射回收失败".into());
        }
        Ok(())
    }

    fn check_long_exclusive(&self, original: &GuestImage) -> Result<(), String> {
        const SPAN: usize = 1536;
        const ADDS: u64 = (SPAN - 4) as u64;
        let mut words = vec![0x91000463_u32; SPAN + 4];
        words[0] = 0xc85f7c20; // ldxr x0,[x1]
        words[1] = 0x910004a5; // add x5,x5,#1: attempts
        words[SPAN - 2] = 0x91000400;
        words[SPAN - 1] = 0xc8027c20;
        words[SPAN] = 0x35000002 | ((-(SPAN as i32) as u32 & 0x7ffff) << 5);
        words[SPAN + 1] = 0xf1000484;
        words[SPAN + 2] = 0x54000001 | ((-(SPAN as i32 + 2) as u32 & 0x7ffff) << 5);
        words[SPAN + 3] = 0xd4000001;
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.file
            .write_all_at(&bytes, CODE_FILE)
            .map_err(|e| e.to_string())?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        let mut input = original.clone();
        input.regs[1] = DATA;
        input.regs[4] = 16;
        input.regs[5] = 0;
        input.pstate = 0x20000000;
        self.file
            .write_all_at(&41_u64.to_le_bytes(), DATA_FILE)
            .map_err(|e| e.to_string())?;
        self.producer.publish(1, &input);
        let (state, actual, _) = self.bounded_result("长独占成功进展")?;
        let attempts = actual.regs[5];
        let mut expected = input.clone();
        expected.regs[0] = 57;
        expected.regs[2] = 0;
        expected.regs[3] = input.regs[3].wrapping_add(attempts * ADDS);
        expected.regs[4] = 0;
        expected.regs[5] = attempts;
        expected.pc = CODE + words.len() as u64 * 4;
        expected.pstate = 0x60000000;
        let mut memory = [0_u8; 8];
        self.file
            .read_exact_at(&mut memory, DATA_FILE)
            .map_err(|e| e.to_string())?;
        if state != SYSCALL
            || attempts < 16
            || u64::from_le_bytes(memory) != 57
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
        {
            return Err(format!(
                "长独占没有成功进展: state={state} attempts={attempts}, {}",
                image_difference(&actual, &expected)
            ));
        }
        let emission = self.engine.probe_emission(CODE).ok_or("长独占没有发射物")?;
        let pending = 0xb9400000 | ((a64shim::abi::engine::PENDING / 4) << 10) | (28 << 5) | 17;
        let polls = emission
            .code
            .iter()
            .filter(|word| **word == pending)
            .count();
        if emission.source_words.len() != SPAN || polls != 2 {
            return Err(format!(
                "长独占周期轮询不完整: words={} polls={polls}",
                emission.source_words.len()
            ));
        }
        let actions: Vec<_> = emission
            .code
            .iter()
            .enumerate()
            .map(|(i, word)| a64shim::isa::decode(*word, i as u64 * 4).action)
            .collect();
        let load = actions.iter().position(|a| matches!(a, a64shim::isa::Action::Memory(m) if m.atomic == a64shim::isa::Atomic::LoadExclusive)).ok_or("没有发射LDXR")?;
        let store = actions.iter().position(|a| matches!(a, a64shim::isa::Action::Memory(m) if m.atomic == a64shim::isa::Atomic::StoreExclusive)).ok_or("没有发射STXR")?;
        if actions[load + 1..store]
            .iter()
            .any(|a| matches!(a, a64shim::isa::Action::Memory(m) if m.write))
        {
            return Err("长独占普通路径插入了额外store".into());
        }
        let mut interrupted = false;
        for attempt in 0..64 {
            self.file
                .write_all_at(&41_u64.to_le_bytes(), DATA_FILE)
                .map_err(|e| e.to_string())?;
            input.regs[4] = 1_000_000_000;
            self.producer.publish(1, &input);
            self.wait_taken(1)?;
            self.interrupt_context(1)?;
            let (state, actual, info) = self.bounded_result("长独占周期中断")?;
            if state != FAULT || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGCHLD
            {
                return Err(format!(
                    "长独占中断没有上报SIGCHLD: state={state} pc={:#x}",
                    actual.pc
                ));
            }
            if actual.pc != CODE + 1024 * 4 {
                continue;
            }
            self.file
                .read_exact_at(&mut memory, DATA_FILE)
                .map_err(|e| e.to_string())?;
            let successes = u64::from_le_bytes(memory)
                .checked_sub(41)
                .ok_or("长独占内存倒退")?;
            let attempts = actual.regs[5];
            if attempts == 0 || successes >= input.regs[4] || actual.regs[2] > 1 {
                return Err("长独占中断计数非法".into());
            }
            let mut expected = input.clone();
            expected.pc = CODE + 1024 * 4;
            expected.regs[0] = 41 + successes;
            expected.regs[2] = actual.regs[2]; // 未完成的当前STXR之前保留上一轮状态。
            expected.regs[3] = input.regs[3].wrapping_add((attempts - 1) * ADDS + 1022);
            expected.regs[4] -= successes;
            expected.regs[5] = attempts;
            if actual.regs != expected.regs || !actual.can_resume_same(&expected) {
                return Err(format!(
                    "长独占周期中断完整现场错误: {}",
                    image_difference(&actual, &expected)
                ));
            }
            eprintln!(
                "PASS long_exclusive progress=16 attempts={attempts} interrupt_attempt={attempt} pc={:#x} full_context store_free polls={polls}",
                actual.pc
            );
            interrupted = true;
            break;
        }
        if !interrupted {
            return Err("64次真实中断均未覆盖长独占的中间轮询".into());
        }
        if self
            .sender
            .call(libc::SYS_munmap as u64, [CODE + 4096, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("长独占额外映射回收失败".into());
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
                0xc85f7c20,
                0x91000400,
                if dynamic {
                    0xd61f00a0
                } else {
                    0x14000000 | (target as u32 - 2)
                },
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
        pressure.extend([
            0x91000400,
            0xc8027c20,
            0x35000002 | ((-66i32 as u32 & 0x7ffff) << 5),
            0xd4000001,
        ]);
        cases.push(("exclusive_all_gpr_and_q", pressure, None));
        for (name, words, target) in cases {
            log::info!("check={name}");
            self.file
                .write_all_at(&41u64.to_ne_bytes(), DATA_FILE)
                .map_err(|e| e.to_string())?;
            self.code(&words)?;
            if words.len() > 1024 {
                self.map(CODE + 4096, 4096, 5, CODE_FILE + 4096)?;
            }
            let mut input = original.clone();
            input.regs[1] = DATA;
            if let Some(target) = target {
                input.regs[5] = target;
            }
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result(name)?;
            if name == "exclusive_cross_page"
                && self
                    .engine
                    .probe_source_word_count(CODE)
                    .is_none_or(|words| words < 1025)
            {
                return Err("跨页独占仍被执行端读取上限拆开".into());
            }
            let mut expected = input;
            expected.regs[0] = 42;
            expected.regs[2] = 0;
            expected.pc = CODE + words.len() as u64 * 4;
            let mut memory = [0; 8];
            self.file
                .read_exact_at(&mut memory, DATA_FILE)
                .map_err(|e| e.to_string())?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || u64::from_ne_bytes(memory) != 42
            {
                return Err(format!(
                    "{name} 未成功或现场错误: state={state}, {}",
                    image_difference(&actual, &expected)
                ));
            }
            if words.len() > 1024
                && self
                    .sender
                    .call(libc::SYS_munmap as u64, [CODE + 4096, 4096, 0, 0, 0, 0])
                    != 0
            {
                return Err(format!("{name} 跨页映射解除失败"));
            }
        }
        for taken in [false, true] {
            log::info!("check=exclusive_abandoned_call taken={taken}");
            self.file
                .write_all_at(&41u64.to_ne_bytes(), DATA_FILE)
                .map_err(|e| e.to_string())?;
            self.code(&[
                0xc85f7c20, 0xb5000062, 0xc8037c20, 0xd4000001, 0x94000004, 0xd503201f, 0xd503201f,
                0xd503201f, 0xd4000001,
            ])?;
            let mut input = original.clone();
            input.regs[1] = DATA;
            input.regs[2] = u64::from(taken);
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("独占放弃路径 BL")?;
            let mut expected = input;
            expected.regs[0] = 41;
            if taken {
                expected.regs[30] = CODE + 20;
                expected.pc = CODE + 36;
            } else {
                expected.regs[3] = 0;
                expected.pc = CODE + 16;
            }
            let mut memory = [0; 8];
            self.file
                .read_exact_at(&mut memory, DATA_FILE)
                .map_err(|e| e.to_string())?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || u64::from_ne_bytes(memory) != 41
            {
                return Err(format!(
                    "exclusive abandoned call: state={state}, {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        Ok(())
    }

    fn check_indirect_fetch_faults(&self, original: &GuestImage) -> Result<(), String> {
        let (_, capacity) = self.engine.probe_window();
        for reg in 0..31 {
            self.code(&[
                0x94000003,
                0xd4000001,
                0xd503201f,
                0xd65f0000 | ((reg as u32) << 5),
            ])?;
            let mut input = original.clone();
            input.regs[reg] = CODE + 4;
            let mut expected = input.clone();
            expected.regs[30] = CODE + 4;
            expected.pc = CODE + 8;
            // 首轮创建返回入口;第二轮覆盖已发布槽和相邻字段读取。
            for _ in 0..2 {
                self.producer.publish(1, &input);
                let (state, actual, _) = self.bounded_result("返回提示命中")?;
                if state != SYSCALL
                    || actual.regs != expected.regs
                    || !actual.can_resume_same(&expected)
                {
                    return Err(format!(
                        "RET x{reg} 返回现场错误: {}",
                        image_difference(&actual, &expected)
                    ));
                }
            }
        }
        for (branch, opcode) in [("BR", 0xd61f0000), ("RET", 0xd65f0000)] {
            for reg in [5usize, 16, 17, 28, 30] {
                self.code(&[opcode | ((reg as u32) << 5)])?;
                for target in [CODE + 1, capacity, u64::MAX - 3, CODE + 0x200000, 0] {
                    let mut input = original.clone();
                    input.regs[reg] = target;
                    self.producer.publish(1, &input);
                    let (state, actual, info) = self.bounded_result("动态取指故障")?;
                    let signo = if target & 3 != 0 {
                        libc::SIGBUS
                    } else {
                        libc::SIGSEGV
                    };
                    if state != FAULT
                        || actual.pc != target
                        || actual.regs != input.regs
                        || actual.sp != input.sp
                        || actual.vectors != input.vectors
                        || actual.tpidr != input.tpidr
                        || actual.pstate & 0xf1000000 != input.pstate & 0xf1000000
                        || i32::from_ne_bytes(info[..4].try_into().unwrap()) != signo
                        || i32::from_ne_bytes(info[8..12].try_into().unwrap()) != 1
                        || u64::from_ne_bytes(info[16..24].try_into().unwrap()) != target
                    {
                        return Err(format!(
                            "{branch} x{reg} 目标 {target:#x} 的取指故障错误: state={state}, signo={}, code={}, addr={:#x}, {}",
                            i32::from_ne_bytes(info[..4].try_into().unwrap()),
                            i32::from_ne_bytes(info[8..12].try_into().unwrap()),
                            u64::from_ne_bytes(info[16..24].try_into().unwrap()),
                            image_difference(&actual, &input)
                        ));
                    }
                }
            }
        }
        // Logical PC zero is valid when mapped; an empty hint must neither hide
        // this entry nor send execution to a null native address.
        let zero_offset = CODE_FILE + 8192;
        let zero_code: Vec<u8> = [0xd2800540u32, 0xd4000001]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        self.file
            .write_all_at(&zero_code, zero_offset)
            .map_err(|e| e.to_string())?;
        self.map(0, 4096, 5, zero_offset)?;
        for opcode in [0xd61f0000, 0xd65f0000] {
            for reg in [5usize, 16, 17, 28, 30] {
                self.code(&[opcode | ((reg as u32) << 5)])?;
                let mut input = original.clone();
                input.regs[reg] = 0;
                for _ in 0..2 {
                    self.producer.publish(1, &input);
                    let (state, actual, _) =
                        self.bounded_result("mapped zero-PC indirect entry")?;
                    let mut expected = input.clone();
                    expected.regs[0] = 42;
                    expected.pc = 8;
                    if state != SYSCALL
                        || actual.regs != expected.regs
                        || !actual.can_resume_same(&expected)
                    {
                        return Err(format!(
                            "zero-PC indirect entry: {}",
                            image_difference(&actual, &expected)
                        ));
                    }
                }
            }
        }
        if self
            .sender
            .call(libc::SYS_munmap as u64, [0, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("unmap zero-PC fixture failed".into());
        }
        Ok(())
    }

    fn check_indirect_registers(&self, original: &GuestImage) -> Result<(), String> {
        for link in [false, true] {
            for reg in 0..31 {
                let mut words = vec![0xd503201f; 18];
                words[0] = (if link { 0xd63f0000 } else { 0xd61f0000 }) | ((reg as u32) << 5);
                words[1] = 0xd4000001;
                words[16] = 0x91000400;
                words[17] = if link { 0xd65f03c0 } else { 0xd4000001 };
                self.code(&words)?;
                let mut input = original.clone();
                input.regs[reg] = CODE + 64;
                let mut expected = input.clone();
                expected.regs[0] += 1;
                expected.pc = CODE + if link { 8 } else { 72 };
                if link {
                    expected.regs[30] = CODE + 4;
                }
                // 首次查 radix 并补填，随后查同一目标；覆盖 x16/x17/x28
                // 的保存槽以及 BLR x30 在改写 LR 之前保存真实目标。
                for _ in 0..3 {
                    let (state, actual, _) = self.run(&input);
                    if state != SYSCALL
                        || actual.regs != expected.regs
                        || !actual.can_resume_same(&expected)
                    {
                        return Err(format!(
                            "{} x{reg} 分支缓存现场错误: {}",
                            if link { "BLR" } else { "BR" },
                            image_difference(&actual, &expected)
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// 调用/返回形状:嵌套与递归、多调用点、改写 LR 的返回、BLR、经 x17 的
    /// 尾跳转、非 x30 返回寄存器,以及返回目标表同槽冲突(f1 与 f2 的返回
    /// 地址相差 1024 字节)。源码见 cr.S 注释;字由 NDK clang 汇编得到。
    fn check_hot_regions(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::translate::{CodeTier, Constant, RelocationKind, RuntimeSymbol};
        // 256次跨页短调用：root BL 采样结束后，函数及循环后继同区发射。
        let mut words = vec![0xd503201f; 1024];
        words[..6].copy_from_slice(&[
            0xd2800000, 0xd2802013, 0x940003fe, 0xf1000673, 0x54ffffc1, 0xd4000001,
        ]);
        words.push(0x91000400);
        // 触及全部GPR，强制区域使用向量别名，#0不改变逻辑值或NZCV。
        words.extend((0..31u32).map(|reg| 0x91000000 | (reg << 5) | reg));
        words.push(0xd65f03c0);
        self.code(&words)?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        // 单独从调用点入场，让每次真实BL都被根采样器观察。
        // 循环的静态区域可以更早形成，但不能代替本项的64次调用证据。
        let mut call = original.clone();
        call.pc = CODE + 8;
        call.regs[0] = 0;
        call.regs[19] = 1;
        let mut expected_call = call.clone();
        expected_call.regs[0] = 1;
        expected_call.regs[19] = 0;
        expected_call.regs[30] = CODE + 12;
        expected_call.pc = CODE + 24;
        expected_call.pstate = 0x60000000;
        for _ in 0..65 {
            let (state, actual, _) = self.run(&call);
            if state != SYSCALL
                || actual.regs != expected_call.regs
                || !actual.can_resume_same(&expected_call)
            {
                return Err(format!(
                    "根调用采样现场错误: {}",
                    image_difference(&actual, &expected_call)
                ));
            }
        }
        let mut expected = original.clone();
        expected.regs[0] = 256;
        expected.regs[19] = 0;
        expected.regs[30] = CODE + 12;
        expected.pc = CODE + 24;
        expected.pstate = (expected.pstate & !0xf0000000) | 0x60000000;
        let (state, actual, _) = self.run(original);
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "热调用区域现场错误: {}",
                image_difference(&actual, &expected)
            ));
        }
        let emission = [CODE + 8, CODE + 4096]
            .into_iter()
            .filter_map(|pc| self.engine.probe_emission(pc))
            .find(|emission| emission.tier == CodeTier::Region)
            .ok_or("没有晋升的调用区域")?;
        if emission.tier != CodeTier::Region
            || emission.additional_sources.is_empty()
            || emission.relocations.iter().any(|relocation| {
                relocation.kind
                    == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::ProfileCounter))
            })
        {
            return Err("调用区域未晋升或仍保留临时采样".into());
        }
        if !emission
            .fault_recipes
            .iter()
            .any(|recipe| !recipe.vector_spills.is_empty())
        {
            return Err("全GPR压力夹具没有覆盖区域向量别名".into());
        }
        eprintln!(
            "HOT_REGION call root={:#x} words={} budget={} code_words={} sources={:?}",
            emission.guest_pc.0,
            emission.source_word_count(),
            emission.instruction_budget,
            emission.code.len(),
            emission
                .source_ranges()
                .map(|(pc, words, _)| (pc.0, words.len()))
                .collect::<Vec<_>>()
        );
        for (index, word) in emission.code.iter().enumerate() {
            eprintln!("REGION_WORD {index:04x} {word:08x}");
        }
        let (changed, replacement, expected_value) = if emission.guest_pc.0 & !4095 == CODE {
            (CODE + 4096, 0x91000c00u32, 768)
        } else {
            (CODE + 12, 0xf1000a73u32, 128)
        };
        self.file
            .write_all_at(&replacement.to_le_bytes(), CODE_FILE + changed - CODE)
            .map_err(|error| error.to_string())?;
        let page = changed & !4095;
        self.map(page, 4096, 5, CODE_FILE + page - CODE)?;
        if self.engine.probe_emission(emission.guest_pc.0).is_some() {
            return Err("辅助源码页重映射未撤销调用区域".into());
        }
        expected.regs[0] = expected_value;
        let (state, actual, _) = self.run(original);
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "辅助来源失效后的现场错误: {}",
                image_difference(&actual, &expected)
            ));
        }
        // BR固定64次后晋升；首次失稳允许重新采样，第二版失稳后停止。
        let mut words = vec![0xd503201f; 514];
        words[0] = 0xd61f0120;
        words[256..258].copy_from_slice(&[0x91000400, 0xd4000001]);
        words[512..514].copy_from_slice(&[0x91001c00, 0xd4000001]);
        self.code(&words)?;
        let mut input = original.clone();
        input.regs[9] = CODE + 1024;
        let mut expected = input.clone();
        expected.regs[0] += 1;
        expected.pc = CODE + 1032;
        for pass in 0..65 {
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "单目标区域第{pass}次现场错误: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        if self
            .engine
            .probe_emission(CODE)
            .is_none_or(|emission| emission.tier != CodeTier::Region)
        {
            return Err("稳定BR目标未晋升".into());
        }
        input.regs[9] = CODE + 2048;
        expected = input.clone();
        expected.regs[0] += 7;
        expected.pc = CODE + 2056;
        for pass in 0..129 {
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "区域目标改变第{pass}次现场错误: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        if self
            .engine
            .probe_emission(CODE)
            .is_none_or(|emission| emission.tier != CodeTier::Region)
        {
            return Err("稳定的新目标没有生成第二版区域".into());
        }
        input.regs[9] = CODE + 1024;
        expected = input.clone();
        expected.regs[0] += 1;
        expected.pc = CODE + 1032;
        for pass in 0..65 {
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "第二版区域失稳第{pass}次现场错误: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        if self
            .engine
            .probe_emission(CODE)
            .is_none_or(|emission| emission.tier != CodeTier::Plain)
        {
            return Err("第二版反复失配未退回普通块".into());
        }
        input.regs[9] += 1;
        let (state, actual, info) = self.run(&input);
        let signo = i32::from_ne_bytes(info[0..4].try_into().unwrap());
        if state != FAULT || actual.pc != input.regs[9] || signo != libc::SIGBUS {
            return Err(format!(
                "未对齐间接目标异常错误 state={state} pc={:#x} signo={signo}",
                actual.pc
            ));
        }
        Ok(())
    }

    fn check_profile_sampling(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::translate::{CodeTier, Constant, RelocationKind, RuntimeSymbol};
        const CANDIDATES: usize = 160;
        const TARGET: usize = 960;
        const RETURN: usize = 964;
        let mut words = vec![0xd503201f; 1024];
        for candidate in 0..CANDIDATES {
            words[candidate * 4..candidate * 4 + 2].copy_from_slice(&[0x91000400, 0xd61f0120]); // add x0,#1; br x9
        }
        words[TARGET] = 0xd4000001;
        words[RETURN] = 0xd65f03c0;
        self.code(&words)?;
        let mut input = original.clone();
        input.regs[9] = CODE + TARGET as u64 * 4;
        let mut expected = input.clone();
        expected.pc = input.regs[9] + 4;
        expected.regs[0] += 1;
        // 工作集超过旧128槽；每轮换一个入口，不能依靠连续调用掩盖冲突。
        for pass in 0..65 {
            for candidate in 0..CANDIDATES {
                input.pc = CODE + candidate as u64 * 16;
                self.producer.publish(1, &input);
                let (state, actual, _) = self.bounded_result("交错候选采样")?;
                if state != SYSCALL
                    || actual.regs != expected.regs
                    || !actual.can_resume_same(&expected)
                {
                    return Err(format!(
                        "候选{candidate}第{pass}轮重放副作用或现场错误: {}",
                        image_difference(&actual, &expected)
                    ));
                }
            }
        }
        for candidate in 0..CANDIDATES {
            let pc = CODE + candidate as u64 * 16;
            let emission = self.engine.probe_emission(pc).ok_or("候选入口丢失")?;
            if emission.tier != CodeTier::Region
                || emission.relocations.iter().any(|relocation| {
                    relocation.kind
                        == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::ProfileCounter))
                })
            {
                return Err(format!("候选{candidate}交错65轮后仍未结束采样"));
            }
            input.pc = pc;
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("已终结候选复用")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || self
                    .engine
                    .probe_emission(pc)
                    .is_none_or(|current| !Arc::ptr_eq(&current, &emission))
            {
                return Err(format!("候选{candidate}再次执行时重新学习或现场错误"));
            }
        }
        input.pc = CODE + RETURN as u64 * 4;
        input.regs[30] = CODE + TARGET as u64 * 4;
        expected = input.clone();
        expected.pc = input.regs[30] + 4;
        let (state, actual, _) = self.run(&input);
        let emission = self
            .engine
            .probe_emission(input.pc)
            .ok_or("单纯RET入口缺失")?;
        if state != SYSCALL
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || emission.tier != CodeTier::Plain
            || emission.relocations.iter().any(|relocation| {
                relocation.kind
                    == RelocationKind::Const(Constant::Runtime(RuntimeSymbol::ProfileCounter))
            })
        {
            return Err("单纯RET仍采样或没有保持完整现场".into());
        }
        Ok(())
    }

    fn check_indirect_call_loop(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{abi::GuestPc, translate::CodeTier};
        for monomorphic in [false, true] {
            let mut words = vec![0xd503201f; 80];
            words[..8].copy_from_slice(&[
                0xaa1f03e3, 0xf8408449, 0xd63f0120, 0x8b000063, 0xf1000421, 0x54ffff81, 0xaa0303e0,
                0xd4000001,
            ]);
            if monomorphic {
                // This is a genuinely new call-site version, not a reset of
                // the terminal decision made for the polymorphic source.
                words[1] = 0xf840844a; // LDR x10,[x2],#8.
                words[2] = 0xd63f0140; // BLR x10.
            }
            for n in 0..4 {
                words[64 + n * 4] = 0xd2800000 | ((n as u32 + 1) << 5);
                words[65 + n * 4] = 0xd65f03c0;
            }
            self.code(&words)?;
            let addresses: Vec<_> = (0..128)
                .map(|i| CODE + 256 + if monomorphic { 0 } else { (i % 4) * 16 })
                .collect();
            self.file
                .write_all_at(
                    &addresses
                        .iter()
                        .flat_map(|v| v.to_le_bytes())
                        .collect::<Vec<_>>(),
                    DATA_FILE,
                )
                .map_err(|e| e.to_string())?;
            let mut input = original.clone();
            input.regs[1] = 128;
            input.regs[2] = DATA;
            input.regs[3] = 0;
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("unresolved call loop")?;
            let mut expected = input;
            expected.regs[0] = if monomorphic { 128 } else { 320 };
            expected.regs[3] = expected.regs[0];
            expected.regs[1] = 0;
            expected.regs[2] = DATA + 1024;
            expected.regs[if monomorphic { 10 } else { 9 }] = *addresses.last().unwrap();
            expected.regs[30] = CODE + 12;
            expected.pc = CODE + 32;
            expected.pstate = (expected.pstate & !0xf0000000) | 0x60000000;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "call-loop mono={monomorphic}: {}",
                    image_difference(&actual, &expected)
                ));
            }
            if !monomorphic
                && self.engine.probe_blocks().iter().any(|b| {
                    b.emission.guest_pc == GuestPc(CODE + 12) && b.emission.tier == CodeTier::Region
                })
            {
                return Err("unresolved BLR created a static loop region".into());
            }
            if monomorphic
                && self.engine.probe_blocks().iter().all(|b| {
                    b.emission.tier != CodeTier::Region
                        || (b.emission.guest_pc != GuestPc(CODE + 4)
                            && !(b.emission.guest_pc == GuestPc(CODE + 256)
                                && b.emission.preferred_target == Some(GuestPc(CODE + 12))))
                })
            {
                return Err(format!(
                    "real monomorphic BLR evidence did not form a trace: {:?}",
                    self.engine
                        .probe_blocks()
                        .iter()
                        .map(|b| (
                            b.emission.guest_pc.0,
                            b.emission.tier,
                            b.emission.preferred_target.map(|p| p.0)
                        ))
                        .collect::<Vec<_>>()
                ));
            }
        }
        eprintln!(
            "PASS indirect_call_loop polymorphic_plain monomorphic_trace real_calls full_context"
        );
        Ok(())
    }

    fn check_hot_callee(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{CodeTier, EntryContract, SourceRange, block},
        };
        const CALLER_B: usize = 16;
        const CALLER_DYNAMIC: usize = 32;
        const CALLEE: usize = 64;
        const EARLY: usize = 80;
        const DYNAMIC: usize = 128;
        const DYNAMIC_TARGET: usize = 144;
        const OTHER: usize = 160;
        const HELPER: usize = 1024;
        let mut words = vec![0xd503201f; HELPER + 2];
        words[..2].copy_from_slice(&[0x94000040, 0xd4000001]);
        words[CALLER_B..CALLER_B + 2].copy_from_slice(&[0xd63f0120, 0xd4000001]);
        words[CALLER_DYNAMIC..CALLER_DYNAMIC + 2].copy_from_slice(&[0xd63f0120, 0xd4000001]);
        words[CALLEE..CALLEE + 6].copy_from_slice(&[
            0xb4000200, // cbz x0,early
            0xa9bf7bfd, // stp x29,x30,[sp,#-16]!
            0x91000400, // add x0,x0,#1
            0x94000000 | (HELPER - CALLEE - 3) as u32,
            0xa8c17bfd, // ldp x29,x30,[sp],#16
            0xd65f03c0,
        ]);
        words[EARLY..EARLY + 2].copy_from_slice(&[0x91001c00, 0xd65f03c0]);
        words[DYNAMIC] = 0xd61f0140; // br x10
        words[DYNAMIC_TARGET..DYNAMIC_TARGET + 2].copy_from_slice(&[0x91002400, 0xd4000001]);
        words[OTHER] = 0xd65f03c0;
        words[HELPER..].copy_from_slice(&[0x91000800, 0xd65f03c0]);
        self.code(&words)?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        let mut input = original.clone();
        input.pc = CODE + CALLEE as u64 * 4;
        input.regs[0] = 40;
        input.regs[30] = CODE + 4;
        // 先建立真实callee入口和后继；让其内部调用的采样与外层错开。
        for _ in 0..2 {
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("callee入口预热")?;
            let mut expected = input.clone();
            expected.regs[0] += 3;
            expected.pc = CODE + 8;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err("callee入口预热现场错误".into());
            }
        }
        // 用已有产品发布接口建立独立内联副本；后续真实选型不能按源码
        // 范围把它误删，只有跨页helper的真实源码变化才应使它失效。
        let (_, capacity) = self.engine.probe_window();
        let sources = [SourceRange::new(GuestPc(CODE + 4), words[1..].to_vec())];
        let block::RegionCompilation::Ready(emission) = block::compile_region(
            GuestPc(CODE),
            &words[..1],
            &sources,
            a64shim::translate::block::RegionGoal::Trace(None),
            EntryContract::canonical(None),
            Geometry::for_capacity(capacity).map_err(str::to_owned)?,
            false,
        )
        .map_err(|error| error.to_string())?
        else {
            return Err("独立内联副本未形成区域".into());
        };
        self.engine
            .probe_publication(vec![*emission], true, || Ok(()))?;
        let independent = self
            .engine
            .probe_emission(CODE)
            .ok_or("独立内联副本未发布")?;
        input.pc = CODE;
        let mut expected = input.clone();
        expected.regs[0] += 3;
        expected.regs[30] = CODE + 4;
        expected.pc = CODE + 8;
        self.producer.publish(1, &input);
        let (state, actual, _) = self.bounded_result("独立内联副本执行")?;
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err("独立内联副本执行现场错误".into());
        }
        input.pc = CODE + CALLER_B as u64 * 4;
        input.regs[9] = CODE + CALLEE as u64 * 4;
        input.regs[30] = original.regs[30];
        for pass in 0..65 {
            let mut expected = input.clone();
            expected.regs[0] += 3;
            expected.regs[30] = input.pc + 4;
            expected.pc = input.pc + 8;
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("BLR提升callee入口")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!("BLR提升callee第{pass}轮现场错误"));
            }
        }
        let callee = self
            .engine
            .probe_emission(CODE + CALLEE as u64 * 4)
            .ok_or("热callee canonical入口缺失")?;
        if callee.tier != CodeTier::Region
            || callee.preferred_target != Some(GuestPc(CODE + CALLER_B as u64 * 4 + 4))
            || callee.entry.id.0 != 0
            || !callee.source_overlaps(GuestPc(CODE + HELPER as u64 * 4), 4)
            || self
                .engine
                .probe_emission(CODE)
                .is_none_or(|current| !Arc::ptr_eq(&current, &independent))
        {
            return Err("callee未晋升，或纯优化替换误删独立内联副本".into());
        }
        for caller in [0, CALLER_B] {
            for value in [0, 40] {
                input.pc = CODE + caller as u64 * 4;
                input.regs[0] = value;
                let mut expected = input.clone();
                expected.regs[0] += if value == 0 { 7 } else { 3 };
                expected.regs[30] = input.pc + 4;
                expected.pc = input.pc + 8;
                self.producer.publish(1, &input);
                let (state, actual, _) = self.bounded_result("callee早退和普通路径")?;
                if state != SYSCALL
                    || actual.regs != expected.regs
                    || !actual.can_resume_same(&expected)
                {
                    return Err(format!("caller{caller}、参数{value}的callee路径错误"));
                }
            }
        }
        // 调用点首目标58次，另一个目标6次：调用点能选型，但被调者的
        // 独立BR只有58次。入口提升不能抹掉这份尚未完成的动态统计。
        input.pc = CODE + CALLER_DYNAMIC as u64 * 4;
        input.regs[0] = original.regs[0];
        input.regs[10] = CODE + DYNAMIC_TARGET as u64 * 4;
        for pass in 0..64 {
            input.regs[9] = CODE + if pass < 58 { DYNAMIC } else { OTHER } as u64 * 4;
            let mut expected = input.clone();
            expected.regs[30] = input.pc + 4;
            if pass < 58 {
                expected.regs[0] += 9;
                expected.pc = CODE + DYNAMIC_TARGET as u64 * 4 + 8;
            } else {
                expected.pc = input.pc + 8;
            }
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("独立动态callee采样")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!("独立动态callee第{pass}次现场错误"));
            }
        }
        if self
            .engine
            .probe_emission(CODE + DYNAMIC as u64 * 4)
            .is_none_or(|emission| emission.tier != CodeTier::Profiling)
        {
            return Err("外层调用点选型取消了callee未完成的动态采样".into());
        }
        input.pc = CODE + DYNAMIC as u64 * 4;
        for _ in 0..7 {
            let mut expected = input.clone();
            expected.regs[0] += 9;
            expected.pc = CODE + DYNAMIC_TARGET as u64 * 4 + 8;
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("继续独立动态采样")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err("独立动态callee继续采样时现场错误".into());
            }
        }
        if self
            .engine
            .probe_emission(input.pc)
            .is_none_or(|emission| emission.tier != CodeTier::Region)
        {
            return Err("callee独立动态统计被重置，64次后未晋升".into());
        }
        self.file
            .write_all_at(&0x91001400u32.to_le_bytes(), CODE_FILE + 4096)
            .map_err(|error| error.to_string())?;
        self.map(CODE + 4096, 4096, 5, CODE_FILE + 4096)?;
        if [CODE, CODE + CALLEE as u64 * 4]
            .into_iter()
            .any(|pc| self.engine.probe_emission(pc).is_some())
        {
            return Err("辅助源码变化没有撤销callee及独立内联副本".into());
        }
        for caller in [0, CALLER_B] {
            input.pc = CODE + caller as u64 * 4;
            input.regs[0] = 40;
            input.regs[9] = CODE + CALLEE as u64 * 4;
            let mut expected = input.clone();
            expected.regs[0] += 6;
            expected.regs[30] = input.pc + 4;
            expected.pc = input.pc + 8;
            self.producer.publish(1, &input);
            let (state, actual, _) = self.bounded_result("callee辅助来源失效")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err("callee辅助来源失效后执行了旧代码".into());
            }
        }
        if self
            .sender
            .call(libc::SYS_munmap as u64, [CODE + 4096, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("callee辅助页解除映射失败".into());
        }
        Ok(())
    }

    fn check_profile_exclusive(directory: &str, original: &GuestImage) -> Result<(), String> {
        for force_missing in [false, true] {
            let harness = Self::new(directory)?;
            harness.engine.probe_preprepare_profiles(!force_missing);
            let mut words = vec![0xd503201f; 34];
            words[..9].copy_from_slice(&[
                0x91000484, // add x4,x4,#1：每次真实尝试计数
                0xc85f7c20, // ldxr x0,[x1]
                0x9400001e, // bl callee
                0x91000400, // add x0,x0,#1
                0xc8027c20, // stxr w2,x0,[x1]
                0x34000062, // cbz w2,done
                0xb5000045, // cbnz x5,done：只用于预热续跑入口
                0x17fffff9, // b retry
                0xd4000001,
            ]);
            words[32..].copy_from_slice(&[0x91000463, 0xd65f03c0]);
            harness.code(&words)?;
            harness
                .file
                .write_all_at(&41u64.to_ne_bytes(), DATA_FILE)
                .map_err(|error| error.to_string())?;
            let mut input = original.clone();
            input.regs[1] = DATA;
            input.regs[3] = 0;
            input.regs[4] = 0;
            input.regs[5] = 1;
            input.regs[30] = CODE + 32;
            // 预编callee、STXR续跑及失败分支，不执行含BL的采样候选。
            for pc in [CODE + 128, CODE + 12, CODE + 24] {
                input.pc = pc;
                harness.producer.publish(1, &input);
                let (state, actual, _) = harness.bounded_result("独占调用续跑预热")?;
                if state != SYSCALL || actual.pc != CODE + 36 {
                    return Err("独占调用的callee/续跑入口预热失败".into());
                }
            }
            if harness.engine.probe_profile_pages() != 0 {
                return Err("独占调用预热意外准备了采样页".into());
            }
            input.pc = CODE;
            input.regs[5] = 0;
            harness.producer.publish(1, &input);
            let (state, actual, _) = harness.bounded_result("LDXR经采样调用后STXR")?;
            let attempts = actual.regs[4];
            let mut expected = input;
            expected.regs[0] = 42;
            expected.regs[2] = 0;
            expected.regs[3] = attempts;
            expected.regs[4] = attempts;
            expected.regs[30] = CODE + 12;
            expected.pc = CODE + 36;
            let mut memory = [0; 8];
            harness
                .file
                .read_exact_at(&mut memory, DATA_FILE)
                .map_err(|error| error.to_string())?;
            if state != SYSCALL
                || !(1..=4096).contains(&attempts)
                || (force_missing && attempts < 2)
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || u64::from_ne_bytes(memory) != 42
                || harness.engine.probe_profile_pages() == 0
            {
                return Err(format!(
                    "独占调用无法有限前进或重放副作用(force_missing={force_missing}, attempts={attempts}): {}",
                    image_difference(&actual, &expected)
                ));
            }
            log::info!("profile_exclusive force_missing={force_missing} attempts={attempts}");
            harness.engine.stop();
            if harness.engine.probe_profile_pages() != 0 {
                return Err("独占调用线程停止后没有归还采样页预算".into());
            }
        }
        Ok(())
    }

    fn check_profile_budget(directory: &str, original: &GuestImage) -> Result<(), String> {
        use a64shim::translate::CodeTier;
        let harness = Self::new(directory)?;
        harness.engine.probe_profile_page_limit(0);
        harness.code(&[0x91000400, 0xd61f0120, 0xd4000001])?;
        let mut input = original.clone();
        input.regs[9] = CODE + 8;
        let mut expected = input.clone();
        expected.regs[0] += 1;
        expected.pc = CODE + 12;
        for pass in 0..66 {
            if pass == 1 {
                harness.engine.probe_profile_page_limit(2048);
            }
            harness.producer.publish(1, &input);
            let (state, actual, _) = harness.bounded_result("采样页预算耗尽")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
                || harness.engine.probe_profile_pages() != 0
                || harness
                    .engine
                    .probe_emission(CODE)
                    .is_none_or(|emission| emission.tier != CodeTier::Plain)
            {
                return Err(format!("预算耗尽第{pass}次现场错误或重新采样"));
            }
        }
        harness.engine.stop();
        if harness.engine.probe_profile_pages() != 0 {
            return Err("预算耗尽实例停止后仍保留采样页credit".into());
        }
        Ok(())
    }

    fn check_hot_region_interrupt(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::translate::CodeTier;
        let mut words = vec![0xd503201f; 258];
        words[0] = 0xd61f0120;
        words[256..].copy_from_slice(&[0x91000400, 0x17fffeff]);
        self.code(&words)?;
        let mut input = original.clone();
        input.regs[9] = CODE + 1024;
        self.producer.publish(1, &input);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self
            .engine
            .probe_emission(CODE)
            .is_none_or(|emission| emission.tier != CodeTier::Region)
            || !self.engine.probe_in_guest(1)
        {
            if Instant::now() >= deadline {
                let _ = self.interrupt_context(1);
                return Err("等待可中断的热区域超时".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(10));
        let start = Instant::now();
        self.interrupt_context(1)?;
        let (state, actual, info) = self.bounded_result("热区域中断")?;
        let mut expected = input;
        expected.regs[0] = actual.regs[0];
        if state != FAULT
            || actual.regs[0] <= original.regs[0]
            || actual.pc != CODE
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGCHLD
        {
            return Err(format!(
                "热区域中断现场错误: {}",
                image_difference(&actual, &expected)
            ));
        }
        eprintln!(
            "HOT_REGION_INTERRUPT ns={} iterations={}",
            start.elapsed().as_nanos(),
            actual.regs[0] - original.regs[0]
        );
        Ok(())
    }

    fn check_region_layout(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, SourceRange, block},
        };
        // 回边单独构成一条指令的节点；它不能因指令下标与布局下标混淆
        // 被错误省略，落入紧随其后的退出节点。
        let words = [
            0x14000001, 0x91000400, 0xd1000421, 0xb4000041, 0x17fffffd, 0xd4000001,
        ];
        self.code(&words)?;
        let block::RegionCompilation::Ready(emission) = block::compile_region(
            GuestPc(CODE),
            &words[..1],
            &[SourceRange::new(GuestPc(CODE + 4), words[1..].to_vec())],
            a64shim::translate::block::RegionGoal::Trace(None),
            EntryContract::canonical(None),
            Geometry::for_capacity(self.engine.ready().capacity).unwrap(),
            false,
        )
        .map_err(|error| error.to_string())?
        else {
            return Err("布局循环区域未生成".into());
        };
        self.engine
            .probe_publication(vec![*emission], true, || Ok(()))?;
        let mut input = original.clone();
        input.regs[1] = 3;
        let mut expected = input.clone();
        expected.regs[0] += 3;
        expected.regs[1] = 0;
        expected.pc = CODE + 24;
        self.producer.publish(1, &input);
        let (state, actual, _) = self.bounded_result("单独回边节点")?;
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "区域布局改变了控制流: {}",
                image_difference(&actual, &expected)
            ));
        }
        self.file
            .write_all_at(
                &[11_u64, 12, 13]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect::<Vec<_>>(),
                DATA_FILE,
            )
            .map_err(|e| e.to_string())?;
        self.file
            .write_all_at(&11_u64.to_le_bytes(), DATA_FILE + 4096 - 8)
            .map_err(|e| e.to_string())?;
        for join in [false, true] {
            let words = if join {
                vec![
                    0xf9400030, 0xb4000062, 0xf9400051, 0x14000001, 0xf940043c, 0xd4000001,
                ]
            } else {
                vec![0xf9400030, 0xb4000042, 0xf9400431, 0xd4000001]
            };
            self.code(&words)?;
            let block::RegionCompilation::Ready(emission) = block::compile_region(
                GuestPc(CODE),
                &words[..2],
                &[SourceRange::new(GuestPc(CODE + 8), words[2..].to_vec())],
                a64shim::translate::block::RegionGoal::Trace(None),
                EntryContract::canonical(None),
                Geometry::for_capacity(self.engine.ready().capacity).unwrap(),
                false,
            )
            .map_err(|e| e.to_string())?
            else {
                return Err("地址钉区域未生成".into());
            };
            self.engine
                .probe_publication(vec![*emission], true, || Ok(()))?;
            for taken in [false, true] {
                for fault in [false, true] {
                    if !join && taken && fault {
                        continue;
                    } // 跳过第二次读取时不触发故障。
                    let mut input = original.clone();
                    input.regs[1] = if fault { DATA + 4096 - 8 } else { DATA };
                    input.regs[2] = if taken { 0 } else { DATA + 16 };
                    let mut expected = input.clone();
                    expected.regs[16] = 11;
                    if join && !taken {
                        expected.regs[17] = 13;
                    }
                    if !fault {
                        if join {
                            expected.regs[28] = 12;
                        } else if !taken {
                            expected.regs[17] = 12;
                        }
                    }
                    expected.pc = CODE
                        + if fault {
                            if join { 16 } else { 8 }
                        } else {
                            words.len() as u64 * 4
                        };
                    let (state, actual, info) = self.run(&input);
                    if state != if fault { FAULT } else { SYSCALL }
                        || actual.regs != expected.regs
                        || !actual.can_resume_same(&expected)
                        || (fault
                            && i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV)
                    {
                        return Err(format!(
                            "区域地址钉 join={join} taken={taken} fault={fault}: {}",
                            image_difference(&actual, &expected)
                        ));
                    }
                }
            }
        }
        eprintln!(
            "PASS region_addresses unique_fallthrough merge taken precise_fault full_context"
        );
        Ok(())
    }

    fn check_return_trace(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, SourceRange, block},
        };
        let caller = CODE + 4096;
        let other = CODE + 8192;
        for reg in [30_u32, 16, 17, 28] {
            let ret = 0xd65f0000 | (reg << 5);
            let mut words = vec![0xd503201f; 2050];
            words[..3].copy_from_slice(&[0x91000400, 0x910043ff, ret]);
            words[1023] = 0x94000000 | (0x04000000 - 1023);
            words[1024..1026].copy_from_slice(&[0x91000800, 0xd4000001]);
            words[2048..].copy_from_slice(&[0x91001000, 0xd4000001]);
            self.code(&words)?;
            self.map(CODE, 12288, 5, CODE_FILE)?;
            let block::RegionCompilation::Ready(emission) = block::compile_region(
                GuestPc(CODE),
                &words[..3],
                &[SourceRange::new(
                    GuestPc(caller),
                    words[1024..1026].to_vec(),
                )],
                block::RegionGoal::Return(GuestPc(caller)),
                EntryContract::canonical(None),
                Geometry::for_capacity(self.engine.ready().capacity).unwrap(),
                false,
            )
            .map_err(|e| e.to_string())?
            else {
                return Err("return trace did not compile".into());
            };
            self.engine
                .probe_publication(vec![*emission], true, || Ok(()))?;
            for sp in [STACK + 1024, STACK + 2048] {
                let mut input = original.clone();
                input.pc = CODE + 4092;
                input.sp = sp;
                input.regs[reg as usize] = caller;
                self.producer.publish(1, &input);
                let (state, actual, _) =
                    self.bounded_result("return trace with a real BL frame")?;
                let mut expected = input;
                expected.regs[0] += 3;
                expected.regs[30] = caller;
                expected.sp += 16;
                expected.pc = caller + 8;
                if state != SYSCALL
                    || actual.regs != expected.regs
                    || !actual.can_resume_same(&expected)
                {
                    return Err(format!(
                        "real BL to RET x{reg}, changed SP: {}",
                        image_difference(&actual, &expected)
                    ));
                }
            }
            for target in [caller, other, caller + 1, self.engine.ready().capacity + 4] {
                for sp in [STACK + 1024, STACK + 2048] {
                    let mut input = original.clone();
                    input.pc = CODE;
                    input.sp = sp;
                    input.regs[reg as usize] = target;
                    let (state, actual, info) = self.run(&input);
                    let fault = target != caller && target != other;
                    let mut expected = input;
                    expected.regs[0] += if target == caller {
                        3
                    } else if target == other {
                        5
                    } else {
                        1
                    };
                    expected.sp += 16;
                    expected.pc = if fault { target } else { target + 8 };
                    if state != if fault { FAULT } else { SYSCALL }
                        || actual.regs != expected.regs
                        || !actual.can_resume_same(&expected)
                        || (fault
                            && i32::from_ne_bytes(info[..4].try_into().unwrap())
                                != if target & 3 != 0 {
                                    libc::SIGBUS
                                } else {
                                    libc::SIGSEGV
                                })
                    {
                        return Err(format!(
                            "RET x{reg} target={target:x} SP={sp:x}: {}",
                            image_difference(&actual, &expected)
                        ));
                    }
                }
            }
            self.file
                .write_all_at(&0x91000c00_u32.to_le_bytes(), CODE_FILE + 4096)
                .map_err(|e| e.to_string())?;
            self.map(caller, 4096, 5, CODE_FILE + 4096)?;
            if self.engine.probe_emission(CODE).is_some() {
                return Err("caller rewrite left a dependent callee trace".into());
            }
            let mut input = original.clone();
            input.pc = CODE;
            input.sp = STACK + 1024;
            input.regs[reg as usize] = caller;
            let (state, actual, _) = self.run(&input);
            let mut expected = input;
            expected.regs[0] += 4;
            expected.sp += 16;
            expected.pc = caller + 8;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err("rewritten return continuation produced stale state".into());
            }
        }
        eprintln!(
            "PASS return_trace real_target other_target misaligned outside_window changed_SP caller_rewrite full_context"
        );
        Ok(())
    }

    fn check_native_continuations(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, SourceRange, block},
        };
        let geometry = Geometry::for_capacity(self.engine.ready().capacity).unwrap();
        // 同一调用者的后继触及全部 GPR，强制向量别名；callee 同时修改
        // 引擎同名寄存器和 Q31，验证续点重新建立的是返回后的完整现场。
        for (call_reg, return_reg, variation) in [
            (9u32, 30u32, 0),
            (30, 30, 0),
            (9, 16, 0),
            (9, 17, 0),
            (9, 28, 0),
            (9, 30, 1),
            (9, 30, 2),
            (9, 30, 3),
        ] {
            let mut words = vec![0xd503201f; 64];
            words[0] = 0xd63f0000 | (call_reg << 5);
            for reg in 0..31u32 {
                words[reg as usize + 1] = 0x91000000 | (reg << 5) | reg;
            }
            words[32] = 0x91001c00; // add x0,x0,#7
            words[33] = 0xd4000001;
            words[35] = 0xd4000001;
            words.extend([0x91000610, 0x91000a31, 0x91000f9c, 0x91001400, 0x6e3f1fff]);
            if return_reg != 30 {
                words.push(0xaa1e03e0 | return_reg); // mov Xret,x30
            }
            match variation {
                1 => words.push(0x910043ff), // add sp,sp,#16
                2 => words.push(0xaa0c03fe), // mov x30,x12
                3 => words.push(0xd4000001), // syscall 后原续点必须失效
                _ => {}
            }
            words.push(0xd65f0000 | (return_reg << 5));
            self.code(&words)?;
            let block::RegionCompilation::Ready(region) = block::compile_region(
                GuestPc(CODE),
                &words[..1],
                &[SourceRange::new(GuestPc(CODE + 4), words[1..].to_vec())],
                a64shim::translate::block::RegionGoal::Trace(None),
                EntryContract::canonical(None),
                geometry,
                false,
            )
            .map_err(|error| error.to_string())?
            else {
                return Err("外部调用没有形成原生续点区域".into());
            };
            if !region
                .fault_recipes
                .iter()
                .any(|recipe| !recipe.vector_spills.is_empty())
            {
                return Err("续点夹具没有覆盖向量别名".into());
            }
            if variation == 0 && call_reg == 9 && return_reg == 30 {
                for (offset, word) in region.code.iter().enumerate() {
                    eprintln!("CONTINUATION_WORD {offset:04x} {word:08x}");
                }
            }
            let callee = block::compile(
                GuestPc(CODE + 256),
                &words[64..],
                EntryContract::canonical(None),
                geometry,
            )
            .map_err(|error| error.to_string())?;
            self.engine
                .probe_publication(vec![*region, callee], true, || Ok(()))?;
            let mut input = original.clone();
            input.regs[call_reg as usize] = CODE + 256;
            input.regs[12] = CODE + 140;
            let mut expected = input.clone();
            expected.regs[0] += 5;
            expected.regs[16] += 1;
            expected.regs[17] += 2;
            expected.regs[28] += 3;
            expected.vectors[31] = [0; 16];
            expected.regs[30] = CODE + 4;
            if return_reg != 30 {
                expected.regs[return_reg as usize] = CODE + 4;
            }
            if variation == 1 {
                expected.sp += 16;
            }
            if variation == 2 {
                expected.regs[30] = CODE + 140;
            }
            self.producer.publish(1, &input);
            let (mut state, mut actual, _) = self.bounded_result("原生续点")?;
            if variation == 3 {
                expected.pc = CODE + (words.len() as u64 - 1) * 4;
                if state != SYSCALL
                    || actual.regs != expected.regs
                    || !actual.can_resume_same(&expected)
                {
                    return Err(format!(
                        "续点 syscall 交接错误: {}",
                        image_difference(&actual, &expected)
                    ));
                }
                // 调用者源码在 syscall 期间改变；不能返回到旧的 +7 代码。
                self.file
                    .write_all_at(&0x91002400u32.to_le_bytes(), CODE_FILE + 128)
                    .map_err(|error| error.to_string())?;
                self.map(CODE, 4096, 5, CODE_FILE)?;
                self.producer.publish(1, &actual);
                (state, actual, _) = self.bounded_result("源码变化后的返回")?;
            }
            if variation != 2 {
                expected.regs[0] += if variation == 3 { 9 } else { 7 };
            }
            expected.pc = CODE + if variation == 2 { 144 } else { 136 };
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "续点 BLR x{call_reg}/RET x{return_reg}/变化{variation}: {}",
                    image_difference(&actual, &expected)
                ));
            }
            let generic = self.engine.probe_emission(CODE + 4).is_some();
            if generic != matches!(variation, 1 | 3) {
                return Err(format!(
                    "续点变化{variation}的后继入口状态错误: generic={generic}"
                ));
            }
        }
        Ok(())
    }

    fn check_return_copies(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            isa::{Base, Reg},
            translate::{EntryContract, SourceRange, block},
        };
        // wrapper A 的 LDR/B 携带 x0 地址钉，wrapper B 的 ADR/BR 进入
        // canonical 副本。嵌套调用共用同一 BLR 和逻辑返回 PC，但原生续点不同。
        let words = [
            0xd2800046, 0x10000189, 0x94000002, 0xd4000001, 0xa9bf7bfd, 0xf940000a, 0x14000004,
            0xa9bf7bfd, 0x1000004b, 0xd61f0160, 0xd63f0120, 0xa8c17bfd, 0xd65f03c0, 0xb40000a6,
            0xa9bf7bfd, 0xd10004c6, 0x97fffff7, 0xa8c17bfd, 0x910004e7, 0xd65f03c0,
        ];
        self.code(&words)?;
        self.file
            .write_all_at(&41u64.to_le_bytes(), DATA_FILE)
            .map_err(|error| error.to_string())?;
        let geometry = Geometry::for_capacity(self.engine.ready().capacity).unwrap();
        let mut emissions = Vec::new();
        for (start, count) in [
            (0, 3),
            (3, 1),
            (4, 3),
            (7, 3),
            (13, 1),
            (14, 3),
            (17, 3),
            (18, 2),
        ] {
            emissions.push(
                block::compile(
                    GuestPc(CODE + start as u64 * 4),
                    &words[start..start + count],
                    EntryContract::canonical(None),
                    geometry,
                )
                .map_err(|error| error.to_string())?,
            );
        }
        for pin in [None, Some(Base::Gpr(Reg::new(0).unwrap()))] {
            let block::RegionCompilation::Ready(region) = block::compile_region(
                GuestPc(CODE + 40),
                &words[10..11],
                &[SourceRange::new(GuestPc(CODE + 44), words[11..13].to_vec())],
                a64shim::translate::block::RegionGoal::Trace(None),
                EntryContract::canonical(pin),
                geometry,
                false,
            )
            .map_err(|error| error.to_string())?
            else {
                return Err("多副本调用点未生成区域".into());
            };
            emissions.push(*region);
        }
        self.engine.probe_publication(emissions, true, || Ok(()))?;
        let mut input = original.clone();
        input.regs[0] = DATA;
        let mut expected = input.clone();
        expected.regs[6] = 0;
        expected.regs[7] += 3;
        expected.regs[9] = CODE + 52;
        expected.regs[10] = 41;
        expected.regs[11] = CODE + 40;
        expected.regs[30] = CODE + 12;
        expected.pc = CODE + 16;
        self.producer.publish(1, &input);
        let (state, actual, _) = self.bounded_result("同调用点的多个原生续点")?;
        if state != SYSCALL
            || actual.regs != expected.regs
            || !actual.can_resume_same(&expected)
            || self.engine.probe_emission(CODE + 44).is_some()
        {
            return Err(format!(
                "多个原生续点配对错误: {}",
                image_difference(&actual, &expected)
            ));
        }
        Ok(())
    }

    fn check_return_overflow(directory: &str, original: &GuestImage) -> Result<(), String> {
        let harness = Self::new(directory)?;
        // 停止区域学习，确保 200 层真实原生调用超过 128 条返回记录。
        harness.engine.probe_profile_page_limit(0);
        let mut words = vec![0xd503201f; 24];
        words[..2].copy_from_slice(&[0x94000010, 0xd4000001]);
        words[16..].copy_from_slice(&[
            0xb40000e6, 0xa9bf7bfd, 0xd10004c6, 0x97fffffd, 0xa8c17bfd, 0x910004e7, 0xd65f03c0,
            0xd65f03c0,
        ]);
        harness.code(&words)?;
        for depth in [1, 200, 200, 1] {
            let mut input = original.clone();
            input.regs[6] = depth;
            let mut expected = input.clone();
            expected.regs[6] = 0;
            expected.regs[7] += depth;
            expected.regs[30] = CODE + 4;
            expected.pc = CODE + 8;
            harness.producer.publish(1, &input);
            let (state, actual, _) = harness.bounded_result("返回栈溢出")?;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "{depth} 层返回栈错误: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        harness.engine.stop();
        Ok(())
    }

    fn check_call_return_shapes(&self, original: &GuestImage) -> Result<(), String> {
        // _start: x0=0; x7=0; x19=300
        // loop:   bl f1; bl leaf; bl leaf; adr x2,alt; bl modlr; add x0,x0,#1000
        // alt:    adr x3,leaf; blr x3; adr x17,leaf; adr x30,back; br x17
        // back:   mov x1,x30; adr x4,cont; ret x4
        // cont:   x6=40; adr x5,rec; blr x5; subs x19,x19,#1; b.ne loop; svc #0
        // leaf:   add x0,x0,#3; ret          modlr: mov x30,x2; ret
        // rec:    递归 x6 层,每层 x7 += 1
        // f1@0x400: 调 f2 后 x0 += 1         f2@0x800: 调 leaf 后 x0 += 2
        let mut words = vec![0xd503201f; 517];
        words[..34].copy_from_slice(&[
            0xd2800000, 0xd2800007, 0xd2802593, 0x940000fd, 0x94000013, 0x94000012, 0x10000062,
            0x94000012, 0x910fa000, 0x100001c3, 0xd63f0060, 0x10000191, 0x1000005e, 0xd61f0220,
            0xaa1e03e1, 0x10000044, 0xd65f0080, 0xd2800506, 0x10000125, 0xd63f00a0, 0xf1000673,
            0x54fffdc1, 0xd4000001, 0x91000c00, 0xd65f03c0, 0xaa0203fe, 0xd65f03c0, 0xb40000c6,
            0xa9bf7bfd, 0xd10004c6, 0x97fffffd, 0xa8c17bfd, 0x910004e7, 0xd65f03c0,
        ]);
        words[256..261]
            .copy_from_slice(&[0xa9bf7bfd, 0x940000ff, 0xa8c17bfd, 0x91000400, 0xd65f03c0]);
        words[512..517]
            .copy_from_slice(&[0xa9bf7bfd, 0x97fffe16, 0xa8c17bfd, 0x91000800, 0xd65f03c0]);
        self.code(&words)?;
        let mut input = original.clone();
        input.pc = CODE;
        input.sp = STACK + 4096;
        let mut expected = input.clone();
        for (reg, value) in [
            (0, 300 * 18),
            (1, CODE + 0x38),
            (2, CODE + 0x24),
            (3, CODE + 0x5c),
            (4, CODE + 0x44),
            (5, CODE + 0x6c),
            (6, 0),
            (7, 300 * 40),
            (17, CODE + 0x5c),
            (19, 0),
            (30, CODE + 0x50),
        ] {
            expected.regs[reg] = value;
        }
        expected.pc = CODE + 0x5c;
        expected.pstate = (expected.pstate & !0xf000_0000) | 0x6000_0000;
        for pass in 0..2 {
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "调用/返回形状第 {pass} 轮: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        // 像持久缓存一样先归一化到 PC 0，再导入不同页内偏移；最后
        // 一组调用的返回地址跨页，仍须写入正确的返回槽并保持 NZCV。
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, block},
        };
        let geometry = Geometry::for_capacity(self.engine.ready().capacity).unwrap();
        for offset in [0usize, 0x3fc, 0xffc] {
            let pc = CODE + offset as u64;
            let mut page = vec![0xd503201f; 2048];
            let program = [0x94000002, 0xd4000001, 0x91000400, 0xd65f03c0];
            page[offset / 4..offset / 4 + program.len()].copy_from_slice(&program);
            self.code(&page)?;
            self.map(CODE, 8192, 5, CODE_FILE)?;
            let mut emissions = Vec::new();
            for (index, count) in [(0, 1), (1, 1), (2, 2)] {
                let mut emission = block::compile(
                    GuestPc(0x12340 + index as u64 * 4),
                    &program[index..index + count],
                    EntryContract::canonical(None),
                    geometry,
                )
                .map_err(|error| error.to_string())?;
                if index == 0 {
                    if !emission.code.contains(&0xf900021e) || !emission.code.contains(&0x910003fe)
                    {
                        return Err("返回记录没有保存调用时的映射 SP".into());
                    }
                    for (offset, word) in emission.code.iter().enumerate() {
                        eprintln!("RETURN_CALL_WORD pc={pc:#x} {offset:04x} {word:08x}");
                    }
                }
                emission.rebase(GuestPc(0));
                emission.rebase(GuestPc(pc + index as u64 * 4));
                emissions.push(emission);
            }
            self.engine.probe_publication(emissions, true, || Ok(()))?;
            let mut input = original.clone();
            input.pc = pc;
            input.sp = STACK + 4096;
            input.regs[0] = 0;
            let mut expected = input.clone();
            expected.regs[0] = 1;
            expected.regs[30] = pc + 4;
            expected.pc = pc + 8;
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "换址调用/返回 {pc:#x}: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        Ok(())
    }

    /// 延迟链接:A 的出口在 B 发布前走入口槽,B 发布后改为直接 B;
    /// 只重映射 B 所在页时,直连到旧 B 的 A 必须一并撤销。
    fn check_late_link(&self, original: &GuestImage) -> Result<(), String> {
        let mut words = vec![0xd503201f_u32; 2048];
        words[0] = 0x14000400; // b CODE+4096
        words[1024] = 0x91000400; // add x0, x0, #1
        words[1025] = 0xd4000001; // svc #0
        let bytes = |words: &[u32]| {
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>()
        };
        self.file
            .write_all_at(&bytes(&words), CODE_FILE)
            .map_err(|e| e.to_string())?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        let mut input = original.clone();
        input.regs[0] = 0;
        let before = self.engine.probe_link_counts().3;
        for expected in 1..=3u64 {
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL || actual.regs[0] != 1 || actual.pc != CODE + 4104 {
                return Err(format!(
                    "延迟链接第 {expected} 轮: {}",
                    image_difference(&actual, &input)
                ));
            }
        }
        if self.engine.probe_link_counts().3 == before {
            return Err("目标发布后出口没有改为直接分支".into());
        }
        words[1024] = 0x91000800; // add x0, x0, #2
        self.file
            .write_all_at(&bytes(&words[1024..]), CODE_FILE + 4096)
            .map_err(|e| e.to_string())?;
        self.map(CODE + 4096, 4096, 5, CODE_FILE + 4096)?;
        let (state, actual, _) = self.run(&input);
        if state != SYSCALL || actual.regs[0] != 2 {
            return Err(format!(
                "目标页重映射后仍执行旧直连: {}",
                image_difference(&actual, &input)
            ));
        }
        Ok(())
    }

    fn check_translation_optimizations(&self, original: &GuestImage) -> Result<(), String> {
        for reg in [5usize, 16, 17, 28] {
            let mut words = vec![0xd503201f; 9];
            words[..3].copy_from_slice(&[
                0x10000100 | reg as u32,
                0x8b010000 | ((reg as u32) << 5),
                0xd61f0000 | ((reg as u32) << 5),
            ]);
            words[8] = 0xd4000001;
            self.code(&words)?;
            let mut expected = original.clone();
            expected.regs[reg] = CODE + 32;
            expected.regs[0] = CODE + 32 + original.regs[1];
            expected.pc = CODE + 36;
            let (state, actual, _) = self.run(original);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "已知 BR x{reg}: {}",
                    image_difference(&actual, &expected)
                ));
            }
        }
        let value = 0x8877665544332211u64;
        self.file
            .write_all_at(&value.to_le_bytes(), DATA_FILE + 256)
            .map_err(|error| error.to_string())?;
        self.code(&[0xf9400043, 0x91002040, 0xf9400044, 0xd4000001])?;
        let mut input = original.clone();
        input.regs[2] = DATA + 256;
        let mut expected = input.clone();
        expected.regs[0] = DATA + 264;
        expected.regs[3] = value;
        expected.regs[4] = value;
        expected.pc = CODE + 16;
        let (state, actual, _) = self.run(&input);
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "只读基址: {}",
                image_difference(&actual, &expected)
            ));
        }
        self.code(&[0xaa1003e0, 0xaa1103e1, 0xaa1c03e2, 0xd4000001])?;
        let mut expected = original.clone();
        for (destination, source) in [(0, 16), (1, 17), (2, 28)] {
            expected.regs[destination] = original.regs[source];
        }
        expected.pc = CODE + 16;
        let (state, actual, _) = self.run(original);
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "只读引擎寄存器: {}",
                image_difference(&actual, &expected)
            ));
        }
        for offset in [256u64, 264, 272] {
            let next = DATA + if offset == 272 { 256 } else { offset + 8 };
            self.file
                .write_all_at(&next.to_le_bytes(), DATA_FILE + offset)
                .map_err(|error| error.to_string())?;
        }
        for reg in [2usize, 16, 17, 28] {
            self.code(&[
                0xf9400000 | ((reg as u32) << 5) | reg as u32,
                0x91000400,
                0xf1000421,
                0x54ffffa1,
                0xd4000001,
            ])?;
            let mut input = original.clone();
            input.regs[0] = 0;
            input.regs[1] = 6;
            input.regs[reg] = DATA + 256;
            let mut expected = input.clone();
            expected.regs[0] = 6;
            expected.regs[1] = 0;
            expected.pstate = (expected.pstate & !0xf0000000) | 0x60000000;
            expected.pc = CODE + 20;
            let (state, actual, _) = self.run(&input);
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "硬件寻址 x{reg} 循环: {}",
                    image_difference(&actual, &expected)
                ));
            }
            input.regs[reg] = DATA + 4096;
            let (state, actual, info) = self.run(&input);
            if state != FAULT
                || actual.regs != input.regs
                || !actual.can_resume_same(&input)
                || u64::from_ne_bytes(info[16..24].try_into().unwrap()) != DATA + 4096
            {
                return Err(format!(
                    "硬件寻址 x{reg} 故障: {}",
                    image_difference(&actual, &input)
                ));
            }
        }
        Ok(())
    }

    fn check_data_mapping(&self, original: &GuestImage) -> Result<(), String> {
        const TARGET: u64 = DATA + 65536;
        const OFFSETS: [u64; 2] = [26 << 20, 27 << 20];
        for (offset, value) in OFFSETS.into_iter().zip([17u64, 29]) {
            self.file
                .write_all_at(&value.to_ne_bytes(), offset)
                .map_err(|error| error.to_string())?;
        }
        self.code(&[0x14000000])?; // b .; 与被重映射的数据页没有源码关系。
        self.producer.publish(1, original);
        self.wait_taken(1)?;
        let before = self.engine.probe_jit_counts();
        for index in 0..64 {
            self.map(TARGET, 4096, 1, OFFSETS[index % 2])?;
            for protection in [3, 1] {
                if self.sender.call(
                    libc::SYS_mprotect as u64,
                    [TARGET, 4096, protection, 0, 0, 0],
                ) != 0
                {
                    return Err("数据映射真实权限变更失败".into());
                }
            }
            if self
                .sender
                .call(libc::SYS_munmap as u64, [TARGET, 4096, 0, 0, 0, 0])
                != 0
            {
                return Err("数据映射真实撤销失败".into());
            }
        }
        let data_pauses = self.engine.probe_jit_counts().1 - before.1;
        // 旧目标改成源码的可写别名后,再映射为只读数据必须走失效路径。
        self.map(TARGET, 4096, 3, CODE_FILE)?;
        self.wait_taken(1)?;
        let before = self.engine.probe_jit_counts();
        self.map(TARGET, 4096, 1, OFFSETS[0])?;
        let alias_pauses = self.engine.probe_jit_counts().1 - before.1;
        self.interrupt_context(1)?;
        let (state, actual, _) = self.bounded_result("只读数据映射期间的执行现场")?;
        if state != FAULT
            || actual.pc != original.pc
            || actual.regs != original.regs
            || !actual.can_resume_same(original)
            || data_pauses != 0
            || alias_pauses == 0
        {
            return Err(format!(
                "只读映射暂停/别名/现场错误: data_pauses={data_pauses}, alias_pauses={alias_pauses}, {}",
                image_difference(&actual, original)
            ));
        }
        // 失败的真实 mmap 不得被当成成功,也不得改掉先前的有效映射。
        let failed = self.sender.call(
            libc::SYS_mmap as u64,
            [
                TARGET,
                4096,
                1,
                (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                u64::MAX,
                0,
            ],
        );
        if failed != -i64::from(libc::EBADF) {
            return Err(format!("无效映射 FD 未保留真实错误: {failed}"));
        }
        self.code(&[0xf9400020, 0xd4000001])?; // ldr x0,[x1]; svc #0。
        let mut input = original.clone();
        input.regs[1] = TARGET;
        for (offset, value) in [(None, 17), (Some(OFFSETS[0]), 17), (Some(OFFSETS[1]), 29)] {
            if let Some(offset) = offset {
                self.map(TARGET, 4096, 1, offset)?;
            }
            let (state, actual, _) = self.run(&input);
            let mut expected = input.clone();
            expected.regs[0] = value;
            expected.pc = CODE + 8;
            if state != SYSCALL
                || actual.regs != expected.regs
                || !actual.can_resume_same(&expected)
            {
                return Err("只读重映射没有实际更换 backing 或破坏执行现场".into());
            }
        }
        if self
            .sender
            .call(libc::SYS_munmap as u64, [TARGET, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("只读数据映射回收失败".into());
        }
        println!(
            "DATA_MAPPING remaps=64 protects=128 unmaps=64 data_pauses=0 alias_pauses={alias_pauses}"
        );
        Ok(())
    }

    fn check_cache_maintenance(&self, original: &GuestImage) -> Result<String, String> {
        const TARGET: u64 = CODE + (1 << 20);
        const TARGET_FILE: u64 = 26 << 20;
        const ITERATIONS: u64 = 256;
        let mut reports = Vec::new();
        let mut avoidable_pauses = 0;
        for (name, words, pages, called) in [
            (
                "new_code_pages_ic",
                vec![0xd50b7522, 0x91400442, 0xf1000421, 0x54ffffa1, 0xd4000001],
                ITERATIONS,
                false,
            ),
            (
                "same_page_ic",
                vec![0xd50b7522, 0xd63f0040, 0xf1000421, 0x54ffffa1, 0xd4000001],
                1,
                true,
            ),
            (
                "unchanged_isb",
                vec![0xd5033fdf, 0xf1000421, 0x54ffffc1, 0xd4000001],
                1,
                false,
            ),
        ] {
            self.code(&words)?;
            self.file
                .write_all_at(
                    &[0x00, 0x04, 0x00, 0x91, 0xc0, 0x03, 0x5f, 0xd6],
                    TARGET_FILE,
                )
                .map_err(|error| error.to_string())?;
            self.map(TARGET, pages * 4096, 5, TARGET_FILE)?;
            let mut input = original.clone();
            input.regs[0] = 0;
            input.regs[1] = ITERATIONS;
            input.regs[2] = TARGET;
            let mut expected = input.clone();
            expected.pc = CODE + words.len() as u64 * 4;
            expected.regs[1] = 0;
            expected.pstate = (expected.pstate & !0xf000_0000) | 0x6000_0000;
            if called {
                expected.regs[0] = ITERATIONS;
                expected.regs[30] = CODE + 8;
            } else if pages != 1 {
                expected.regs[2] += pages * 4096;
            }
            // 让现有有限采样完成；计数只取预热后的增量。
            for _ in 0..2 {
                let (state, actual, _) = self.run(&input);
                if state != SYSCALL || actual.regs != expected.regs {
                    return Err(format!("{name} 预热结果错误"));
                }
            }
            let before = self.engine.probe_jit_counts();
            let start = Instant::now();
            let (state, actual, _) = self.run(&input);
            let elapsed_ns = start.elapsed().as_nanos();
            let after = self.engine.probe_jit_counts();
            if state != SYSCALL
                || actual.regs != expected.regs
                || actual.pc != expected.pc
                || actual.sp != expected.sp
                || actual.pstate != expected.pstate
                || actual.vectors != expected.vectors
                || actual.tpidr != expected.tpidr
                || actual.fpcr != expected.fpcr
                || actual.fpsr != expected.fpsr
            {
                return Err(format!(
                    "{name} 现场不透明: {}",
                    image_difference(&actual, &expected)
                ));
            }
            let requests = after.0 - before.0;
            let pauses = after.1 - before.1;
            let retired = after.2 - before.2;
            let republished = after.3 - before.3;
            if requests != ITERATIONS {
                return Err(format!("{name} 未完整执行 {ITERATIONS} 次维护指令"));
            }
            avoidable_pauses += pauses;
            reports.push(format!(
                "{{\"case\":\"{name}\",\"iterations\":{ITERATIONS},\"elapsed_ns\":{elapsed_ns},\"maintenance_requests\":{requests},\"pause_calls\":{pauses},\"retired_blocks\":{retired},\"published_blocks_after_warmup\":{republished}}}"
            ));
            if self
                .sender
                .call(libc::SYS_munmap as u64, [TARGET, pages * 4096, 0, 0, 0, 0])
                != 0
            {
                return Err(format!("{name} 目标页清理失败"));
            }
        }
        let report = format!("[{}]", reports.join(","));
        println!("JIT_MAINTENANCE {report}");
        if avoidable_pauses != 0 {
            return Err(format!("未改变源码的维护产生 {avoidable_pauses} 次暂停"));
        }
        Ok(report)
    }

    fn check_ic_fault(&self, original: &GuestImage) -> Result<String, String> {
        self.code(&[0xd50b7522, 0xd4000001])?;
        let (base, capacity) = self.engine.probe_window();
        let mut input = original.clone();
        input.regs[2] = capacity - 4096;
        let mut native = input.clone();
        native.regs[2] += base.0;
        let reference = crate::reference::run_outcome(native, vec![0xd50b7522], base, capacity)?;
        let native_signal = i32::from_ne_bytes(reference.signal_info[..4].try_into().unwrap());
        let native_completed = native_signal == libc::SIGTRAP && reference.image.pc == CODE + 4;
        let before = self.engine.probe_jit_counts();
        let (state, actual, info) = self.run(&input);
        let after = self.engine.probe_jit_counts();
        let mut expected = input.clone();
        expected.pc = if native_completed { CODE + 8 } else { CODE };
        if state != if native_completed { SYSCALL } else { FAULT }
            || actual.pc != expected.pc
            || actual.regs != expected.regs
            || actual.sp != expected.sp
            || actual.pstate != expected.pstate
            || actual.vectors != expected.vectors
            || actual.tpidr != expected.tpidr
            || actual.fpsr != expected.fpsr
            || actual.fpcr != expected.fpcr
            || after.0 - before.0 != u64::from(native_completed)
            || (!native_completed
                && (info[..4] != reference.signal_info[..4]
                    || info[8..12] != reference.signal_info[8..12]
                    || info[16..24] != reference.signal_info[16..24]))
        {
            return Err(format!(
                "IC 权限/故障与原生不一致(native_signal={native_signal}, state={state}, native_info={:?}, dbt_info={:?}): {}",
                &reference.signal_info[..24],
                &info[..24],
                image_difference(&actual, &expected)
            ));
        }
        Ok(format!(
            "{{\"native_completed\":{native_completed},\"native_signal\":{native_signal},\"maintenance_requests\":{}}}",
            after.0 - before.0,
        ))
    }

    fn check_instruction_sync(
        &self,
        original: &GuestImage,
        write: &mut CodeWriter<'_>,
    ) -> Result<(), String> {
        (|| {
            for synchronize in [false, true] {
                self.code(&[
                    0x52800022, // mov w2,#1
                    0x889ffc62, // stlr w2,[x3]: 已实际进入 guest
                    0x88dffc22, // ldar w2,[x1]
                    0x34ffffe2, // cbz w2,CODE+8
                    if synchronize { 0xd5033fdf } else { 0xd503201f },
                    0x14000003, // b CODE+32
                    0xd503201f,
                    0xd503201f,
                    0xd2800020,
                    0xd4000001,
                ])?;
                self.file
                    .write_all_at(&1u32.to_ne_bytes(), DATA_FILE)
                    .map_err(|e| e.to_string())?;
                let mut input = original.clone();
                input.regs[1] = DATA;
                input.regs[3] = DATA + 4;
                let (state, old, _) = self.run(&input);
                if state != SYSCALL || old.regs[0] != 1 {
                    return Err("ISB 同步检查预热失败".into());
                }
                if synchronize {
                    let mut target = original.clone();
                    target.pc = CODE + 32;
                    let _ = self.run(&target);
                    let before = self
                        .engine
                        .probe_emission(CODE + 32)
                        .ok_or("ISB 目标未缓存")?;
                    let (state, unchanged, _) = self.run(&input);
                    let after = self
                        .engine
                        .probe_emission(CODE + 32)
                        .ok_or("ISB 目标丢失")?;
                    if state != SYSCALL || unchanged.regs[0] != 1 || !Arc::ptr_eq(&before, &after) {
                        return Err("ISB 无改码时仍撤销了原有目标".into());
                    }
                }
                self.file
                    .write_all_at(&[0; 8], DATA_FILE)
                    .map_err(|e| e.to_string())?;
                self.producer.publish(1, &input);
                self.wait_taken(1)?;
                let deadline = Instant::now();
                loop {
                    let mut seen = [0; 4];
                    self.file
                        .read_exact_at(&mut seen, DATA_FILE + 4)
                        .map_err(|e| e.to_string())?;
                    if u32::from_ne_bytes(seen) == 1 {
                        break;
                    }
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
                self.file
                    .write_all_at(&1u32.to_ne_bytes(), DATA_FILE)
                    .map_err(|e| e.to_string())?;
                let (state, actual, _) = self.bounded_result("ISB 即时源码同步")?;
                let mut expected = input;
                expected.regs[0] = if synchronize { 2 } else { 1 };
                expected.regs[2] = 1;
                expected.pc = CODE + 40;
                if state != SYSCALL
                    || actual.regs != expected.regs
                    || actual.vectors != expected.vectors
                    || actual.sp != expected.sp
                    || actual.pc != expected.pc
                    || actual.tpidr != expected.tpidr
                    || actual.pstate != expected.pstate
                    || actual.fpsr != expected.fpsr
                    || actual.fpcr != expected.fpcr
                {
                    return Err(format!(
                        "ISB 同步或 NOP 对照失败(sync={synchronize}): {}",
                        image_difference(&actual, &expected)
                    ));
                }
            }
            Ok(())
        })()
    }

    fn check_guest_code_store(&self, original: &GuestImage) -> Result<String, String> {
        let mut reports = Vec::new();
        for alias_after_translation in [false, true] {
            let alias = CODE + 8192;
            let target_offset: u64 = if alias_after_translation { 4096 } else { 512 };
            let length = if alias_after_translation { 8192 } else { 4096 };
            let target_index = target_offset as usize / 4;
            let mut words = vec![0xd503201f; target_index + 2];
            words[..4].copy_from_slice(&[0x52800800, 0x72ba5000, 0xb9000020, 0xd4000001]);
            if alias_after_translation {
                // 正常 JIT 发布顺序：写别名清 D-cache,执行别名清 I-cache。
                words[3..9].copy_from_slice(&[
                    0xd50b7b21, 0xd5033b9f, 0xd50b7522, 0xd5033b9f, 0xd5033fdf, 0xd4000001,
                ]);
            }
            words[target_index] = 0xd2800020;
            words[target_index + 1] = 0xd4000001;
            self.code(&words)?;
            if alias_after_translation {
                self.map(CODE, length, 5, CODE_FILE)?;
            }
            if !alias_after_translation {
                self.map(alias, length, 3, CODE_FILE)?;
            }
            let mut target = original.clone();
            target.pc = CODE + target_offset;
            let (state, value, _) = self.run(&target);
            if state != SYSCALL || value.regs[0] != 1 {
                return Err("别名写入探针预热失败".into());
            }
            let old = self
                .engine
                .probe_emission(target.pc)
                .ok_or("缺少 RX 译码")?;
            let counts = self.engine.probe_jit_counts();
            if alias_after_translation {
                self.map(alias, length, 3, CODE_FILE)?;
                let current = self
                    .engine
                    .probe_emission(target.pc)
                    .ok_or("新别名误删 RX 译码")?;
                if !Arc::ptr_eq(&old, &current) {
                    return Err("保护成功的新别名不应重译未变化的 RX 代码".into());
                }
            }
            let (protected, before) = self.engine.probe_code_protection(alias + target_offset);
            if !protected {
                return Err("源码的可写别名没有安装 DBT 保护".into());
            }
            let mut writer = original.clone();
            writer.regs[1] = alias + target_offset;
            writer.regs[2] = target.pc;
            let writer_end = CODE + if alias_after_translation { 36 } else { 16 };
            let (state, actual, info) = self.run(&writer);
            if state != SYSCALL
                || actual.pc != writer_end
                || actual.regs[0] != 0xd2800040
                || self.engine.probe_code_protection(alias + target_offset).1 <= before
            {
                return Err(format!(
                    "guest 代码写入保护故障未失效并重试原 store: state={state} pc={:#x} x0={:#x} protection={:?} before={before} signo={} code={} address={:#x}",
                    actual.pc,
                    actual.regs[0],
                    self.engine.probe_code_protection(alias + target_offset),
                    i32::from_ne_bytes(info[..4].try_into().unwrap()),
                    i32::from_ne_bytes(info[8..12].try_into().unwrap()),
                    u64::from_ne_bytes(info[16..24].try_into().unwrap())
                ));
            }
            let (state, actual, _) = self.run(&target);
            if state != SYSCALL || actual.regs[0] != 2 || actual.pc != target.pc + 8 {
                return Err("guest store 后仍命中旧源码".into());
            }
            if alias_after_translation
                && (self
                    .engine
                    .probe_emission(target.pc)
                    .ok_or("新源码没有发布")?
                    .source_check_resume
                    .is_some()
                    || !self.engine.probe_code_protection(alias + target_offset).0)
            {
                return Err("空索引 IC 后没有重新保护新源码及其可写别名".into());
            }
            let after = self.engine.probe_jit_counts();
            let write_faults = self.engine.probe_code_protection(alias + target_offset).1 - before;
            let maintenance_requests = after.0 - counts.0;
            let pause_calls = after.1 - counts.1;
            let retired_blocks = after.2 - counts.2;
            let published_blocks = after.3 - counts.3;
            reports.push(format!(
                "{{\"alias_after_translation\":{alias_after_translation},\"write_faults\":{write_faults},\"maintenance_requests\":{maintenance_requests},\"pause_calls\":{pause_calls},\"retired_blocks\":{retired_blocks},\"published_blocks\":{published_blocks}}}"
            ));
            // 同样的写入对真正只读的 guest 映射必须成为真实故障,
            // 不能被 DBT 标记误吞或恢复写权限。
            if self
                .sender
                .call(libc::SYS_mprotect as u64, [alias, length, 1, 0, 0, 0])
                != 0
            {
                return Err("代码写入探针 mprotect 失败".into());
            }
            let before = self.engine.probe_code_protection(alias + target_offset).1;
            let (state, actual, info) = self.run(&writer);
            if state != FAULT
                || actual.pc != CODE + 8
                || i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
                || self.engine.probe_code_protection(alias + target_offset).1 != before
            {
                return Err("真实 guest 只读故障被代码保护逻辑吞掉".into());
            }
            if self
                .sender
                .call(libc::SYS_munmap as u64, [alias, length, 0, 0, 0, 0])
                != 0
            {
                return Err("guest 代码写入别名解除失败".into());
            }
        }
        let reports = format!("[{}]", reports.join(","));
        println!("JIT_WRITE_ALIASES {reports}");
        Ok(reports)
    }

    fn check_ic_publication(&self, original: &GuestImage) -> Result<String, String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, block},
        };
        const TARGET: u64 = CODE + (1 << 20);
        const TARGET_FILE: u64 = 26 << 20;
        let mut saved_data = [0; 12];
        self.file
            .read_exact_at(&mut saved_data, DATA_FILE)
            .map_err(|error| error.to_string())?;
        // 先在原生代码中等待第一道门；IC 后等发布完成再调用目标。
        // 这样“空索引检查后才发布旧候选”的错误不能靠冷入口复核掩盖。
        self.code(&[
            0x52800024, 0x889ffc64, 0x88dffc24, 0x34ffffe4, 0xd50b7522, 0x88dffca4, 0x34ffffe4,
            0xd63f0040, 0xd4000001,
        ])?;
        for offset in [0, 4096] {
            self.file
                .write_all_at(
                    &[0x20, 0x00, 0x80, 0xd2, 0xc0, 0x03, 0x5f, 0xd6],
                    TARGET_FILE + offset,
                )
                .map_err(|error| error.to_string())?;
        }
        self.map(TARGET, 8192, 5, TARGET_FILE)?;
        self.file
            .write_all_at(&[1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0], DATA_FILE)
            .map_err(|error| error.to_string())?;
        let mut image = original.clone();
        image.regs[1] = DATA;
        image.regs[2] = TARGET + 4096;
        image.regs[3] = DATA + 4;
        image.regs[5] = DATA + 8;
        let (state, warm, _) = self.run(&image);
        if state != SYSCALL || warm.regs[0] != 1 || self.engine.probe_cached_entry(GuestPc(TARGET))
        {
            return Err("并发发布探针没有建立空目标索引与已热入口".into());
        }
        image.regs[2] = TARGET;
        self.file
            .write_all_at(&[0; 12], DATA_FILE)
            .map_err(|error| error.to_string())?;
        self.producer.publish(2, &image);
        let entered = Instant::now();
        loop {
            let mut marker = [0; 4];
            self.file
                .read_exact_at(&mut marker, DATA_FILE + 4)
                .map_err(|error| error.to_string())?;
            if u32::from_ne_bytes(marker) == 1 {
                break;
            }
            if entered.elapsed() > Duration::from_secs(5) {
                return Err("并发发布前 guest 没有进入原生等待区".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let emission = block::compile(
            GuestPc(TARGET),
            &[0xd2800020, 0xd65f03c0],
            EntryContract::canonical(None),
            Geometry::for_capacity(self.engine.ready().capacity).map_err(str::to_owned)?,
        )
        .map_err(|error| error.to_string())?;
        let before = self.engine.probe_jit_counts();
        let (validated, wait_validated) = std::sync::mpsc::sync_channel(1);
        let (release, wait_release) = std::sync::mpsc::sync_channel(1);
        let engine = Arc::clone(&self.engine);
        std::thread::scope(|scope| -> Result<(), String> {
            let publisher = scope.spawn(move || {
                engine.probe_publication(vec![emission], true, || {
                    validated.send(()).map_err(|error| error.to_string())?;
                    wait_release
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|error| error.to_string())
                })
            });
            wait_validated
                .recv_timeout(Duration::from_secs(5))
                .map_err(|error| error.to_string())?;
            // 通过 backing FD 写入，确实绕过 executor 的宿主页保护。
            self.file
                .write_all_at(&0xd2800040u32.to_le_bytes(), TARGET_FILE)
                .map_err(|error| error.to_string())?;
            self.file
                .write_all_at(&1u32.to_ne_bytes(), DATA_FILE)
                .map_err(|error| error.to_string())?;
            let requested = Instant::now();
            while self.engine.probe_jit_counts().0 == before.0 {
                if requested.elapsed() > Duration::from_secs(5) {
                    return Err("并发发布探针没有执行 IC 边界".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            release.send(()).map_err(|error| error.to_string())?;
            publisher
                .join()
                .map_err(|_| "发布线程异常结束".to_owned())??;
            self.file
                .write_all_at(&1u32.to_ne_bytes(), DATA_FILE + 8)
                .map_err(|error| error.to_string())?;
            Ok(())
        })?;
        let finished = Instant::now();
        while self.producer.state(2) == a64shim::abi::shm::NONE {
            if finished.elapsed() > Duration::from_secs(5) {
                return Err("并发 IC 之后未完成实际目标调用".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (state, actual, _) = self.producer.wait(2);
        let mut expected = image.clone();
        expected.regs[0] = 2;
        expected.regs[4] = 1;
        expected.regs[30] = CODE + 32;
        expected.pc = CODE + 36;
        if state != SYSCALL
            || actual.regs != expected.regs
            || actual.pc != expected.pc
            || actual.sp != expected.sp
            || actual.pstate != expected.pstate
            || actual.vectors != expected.vectors
            || actual.tpidr != expected.tpidr
            || actual.fpcr != expected.fpcr
            || actual.fpsr != expected.fpsr
        {
            return Err(format!(
                "并发 IC 放过旧候选或损坏现场: {}",
                image_difference(&actual, &expected)
            ));
        }
        let after = self.engine.probe_jit_counts();
        let report = format!(
            "{{\"maintenance_requests\":{},\"pause_calls\":{},\"retired_blocks\":{},\"published_blocks\":{},\"result\":2}}",
            after.0 - before.0,
            after.1 - before.1,
            after.2 - before.2,
            after.3 - before.3,
        );
        if self
            .sender
            .call(libc::SYS_munmap as u64, [TARGET, 8192, 0, 0, 0, 0])
            != 0
        {
            return Err("并发发布目标页清理失败".into());
        }
        self.file
            .write_all_at(&saved_data, DATA_FILE)
            .map_err(|error| error.to_string())?;
        println!("JIT_CONCURRENT_PUBLICATION {report}");
        Ok(report)
    }

    fn check_jit_reprotection(&self, original: &GuestImage) -> Result<(), String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, SourceRange, block},
        };
        let alias = CODE + 16384;
        let root = [0x940003f0, 0xf1000421, 0x54ffffc1, 0xd4000001];
        let leaf = [0x91000400, 0xd65f03c0];
        let mut words = vec![0xd503201f; 1026];
        words[..2].copy_from_slice(&[0xb9000020, 0xd4000001]);
        words[16..20].copy_from_slice(&root);
        words[1024..].copy_from_slice(&leaf);
        self.code(&words)?;
        self.map(CODE, 8192, 5, CODE_FILE)?;
        self.map(alias, 8192, 3, CODE_FILE)?;
        let mut reader = original.clone();
        reader.pc = CODE + 64;
        reader.regs[0] = 0;
        reader.regs[1] = 1024;
        let check = |value| -> Result<(), String> {
            self.producer.publish(1, &reader);
            let (state, actual, _) = self.bounded_result("JIT 页恢复")?;
            let mut expected = reader.clone();
            expected.regs[0] = value;
            expected.regs[1] = 0;
            expected.regs[30] = CODE + 68;
            expected.pstate = (expected.pstate & !0xf0000000) | 0x60000000;
            expected.pc = CODE + 80;
            if state != SYSCALL
                || actual.regs != expected.regs
                || actual.vectors != expected.vectors
                || !actual.can_resume_same(&expected)
            {
                return Err(format!(
                    "JIT 页恢复破坏现场: {}",
                    image_difference(&actual, &expected)
                ));
            }
            Ok(())
        };
        check(1024)?;
        let mut writer = original.clone();
        for offset in [512, 4096 + 512] {
            if !self.engine.probe_code_protection(alias + offset).0 {
                return Err("JIT 预热没有保护全部可写别名".into());
            }
            writer.regs[0] = 123;
            writer.regs[1] = alias + offset;
            self.producer.publish(1, &writer);
            let (state, actual, _) = self.bounded_result("JIT 同页数据写入")?;
            if state != SYSCALL || actual.pc != CODE + 8 {
                return Err("同页数据写入未重试成功".into());
            }
        }
        // 显式发布跨两页的检查区域,覆盖一个区域依赖多个脏源码页。
        let geometry = Geometry::for_capacity(self.engine.ready().capacity).unwrap();
        let mut sources = vec![SourceRange::new(GuestPc(CODE + 4096), leaf.to_vec())];
        let mut region = None;
        for _ in 0..8 {
            match block::compile_region(
                GuestPc(CODE + 64),
                &root,
                &sources,
                a64shim::translate::block::RegionGoal::Trace(None),
                EntryContract::canonical(None),
                geometry,
                true,
            )
            .map_err(|error| error.to_string())?
            {
                block::RegionCompilation::Ready(emission) => {
                    region = Some(emission);
                    break;
                }
                block::RegionCompilation::NeedSource(pc) => {
                    let index =
                        usize::try_from((pc.0 - CODE) / 4).map_err(|error| error.to_string())?;
                    let source = words.get(index..).ok_or("JIT 探针请求了未知源码")?;
                    sources.push(SourceRange::new(pc, source.to_vec()));
                }
                block::RegionCompilation::NoRegion(_) => break,
            }
        }
        let emission = region.ok_or("JIT 双页探针未生成区域")?;
        let pages: std::collections::BTreeSet<_> = emission
            .source_ranges()
            .map(|(pc, _, _)| pc.0 & !4095)
            .collect();
        if pages.len() != 2 {
            return Err("JIT 区域未覆盖两个源码页".into());
        }
        self.engine
            .probe_publication(vec![*emission], false, || Ok(()))?;
        check(1024)?;
        for offset in [0, 4096] {
            if !self.engine.probe_code_protection(alias + offset).0 {
                return Err("成功核对后没有恢复全部源码别名保护".into());
            }
        }
        // 恢复快路径后仍须捕获下一次真正改码,不能因热度而信任旧源码。
        let before = self.engine.probe_code_protection(alias + 4096).1;
        writer.regs[0] = 0x91000800;
        writer.regs[1] = alias + 4096;
        self.producer.publish(1, &writer);
        let (state, actual, _) = self.bounded_result("JIT 恢复后改码")?;
        if state != SYSCALL
            || actual.pc != CODE + 8
            || self.engine.probe_code_protection(alias + 4096).1 <= before
        {
            return Err("JIT 恢复后改码没有触发失效".into());
        }
        check(2048)?;
        if self
            .sender
            .call(libc::SYS_munmap as u64, [alias, 8192, 0, 0, 0, 0])
            != 0
        {
            return Err("JIT 恢复探针别名解除失败".into());
        }
        self.map(CODE, 4096, 5, CODE_FILE)
    }

    fn check_restored_source(
        &self,
        original: &GuestImage,
        write: &mut CodeWriter<'_>,
    ) -> Result<(), String> {
        self.code(&[0xd2800020, 0xd4000001])?;
        let (state, image, _) = self.run(original);
        if state != SYSCALL || image.regs[0] != 1 {
            return Err("恢复入口探针初值错误".into());
        }
        // 不发送映射/权限/缓存失效通知，只修改共享 backing。
        write(&self.file, CODE_FILE, &0xd2800040u32.to_ne_bytes())?;
        let (state, image, _) = self.run(original);
        if state != SYSCALL || image.regs[0] != 2 {
            return Err("context 恢复仍执行旧源码".into());
        }
        Ok(())
    }

    fn create_executor(&mut self, id: usize) -> Result<(), String> {
        let (reader, writer) = sys::SignalPipe::pair().map_err(|e| e.to_string())?;
        self.tids[id] = self
            .engine
            .create_thread(id as u32, reader)
            .map_err(|e| e.to_string())?;
        self.interrupts[id] = Some(writer);
        Ok(())
    }

    fn interrupt_context(&self, id: u32) -> Result<(), String> {
        let handle = self.producer.interrupt(id);
        let tid = self.tids.get(handle as usize).copied().unwrap_or(0);
        if tid <= 0 {
            return Err(format!("上下文 {id} 没有已登记的执行线程: handle={handle}"));
        }
        let writer = self
            .interrupts
            .get(handle as usize)
            .and_then(Option::as_ref)
            .ok_or("缺少中断 pipe")?;
        let byte = 1u8;
        let result = sys::syscall(
            libc::SYS_write as u64,
            [
                writer.as_raw_fd() as u64,
                &byte as *const u8 as u64,
                1,
                0,
                0,
                0,
            ],
        );
        if result != 1 && result != -i64::from(libc::EAGAIN) {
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
        self.create_executor(2)?;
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
            scope.spawn(|| {
                together.wait();
                self.engine.stop();
            });
            together.wait();
            self.engine.stop();
        });
        let elapsed = start.elapsed().as_nanos();
        if self.engine.probe_in_guest(first)
            || self.engine.probe_in_guest(second)
            || !matches!(
                self.engine
                    .create_thread(0, sys::SignalPipe::pair().map_err(|e| e.to_string())?.0),
                Err(EngineError::Stopped)
            )
            || !matches!(self.engine.start_thread(1), Err(EngineError::Stopped))
        {
            return Err("停止返回后执行线程仍运行或允许重新启动".into());
        }
        Ok(elapsed)
    }
    async fn wait_persisted(
        directory: &str,
        group: &str,
        minimum: usize,
        deadline: Instant,
    ) -> Result<(), String> {
        while a64shim::runtime::cache::CacheRuntime::probe_persisted(
            std::path::Path::new(directory),
            group,
        ) < minimum
        {
            if Instant::now() > deadline {
                return Err("compiled bundles were not completely published".into());
            }
            async_io::Timer::after(Duration::from_millis(4)).await;
        }
        Ok(())
    }
}

pub async fn cache_interop(directory: &str) -> Result<(), String> {
    use a64shim::abi::GuestPc;
    let first = Harness::create(Some(directory.into()))?;
    let mut words = vec![0xd503201f; 32];
    words.extend([0xd2800020, 0xd4000001]);
    words.resize(64, 0xd503201f);
    words.extend([0xd503201f; 32]);
    words.extend([0xd2800040, 0xd4000001]);
    first.code(&words)?;
    let input = GuestImage {
        pc: CODE,
        sp: STACK + 4096,
        ..Default::default()
    };
    let (state, result, _) = first.run(&input);
    if state != SYSCALL || result.regs[0] != 1 {
        return Err("first cache producer execution failed".into());
    }
    let group = first
        .engine
        .probe_cache_group(GuestPc(CODE))
        .ok_or("cache group unavailable")?;
    // Persist separately so shutdown cannot cancel a still-queued sibling.
    // Both producer fences share the original five-second deadline.
    let persisted_by = Instant::now() + Duration::from_secs(5);
    Harness::wait_persisted(directory, &group, 1, persisted_by).await?;
    let mut other = input.clone();
    other.pc = CODE + 256;
    let (state, other_result, _) = first.run(&other);
    if state != SYSCALL || other_result.regs[0] != 2 {
        return Err("second cached entry producer failed".into());
    }
    Harness::wait_persisted(directory, &group, 2, persisted_by).await?;
    drop(first);
    let second = Harness::create(Some(directory.into()))?;
    second.code(&words)?;
    let deadline = Instant::now();
    loop {
        let (state, actual, _) = second.run(&input);
        if state != SYSCALL
            || actual.regs != result.regs
            || actual.vectors != result.vectors
            || actual.pc != result.pc
            || actual.sp != result.sp
            || actual.tpidr != result.tpidr
            || actual.pstate != result.pstate
            || actual.fpsr != result.fpsr
            || actual.fpcr != result.fpcr
        {
            return Err(format!(
                "cached execution changed context: {}",
                image_difference(&actual, &result)
            ));
        }
        if second.engine.probe_cache_imports() >= 2
            && second.engine.probe_cached_entry(GuestPc(CODE + 256))
        {
            break;
        }
        if deadline.elapsed() > Duration::from_secs(5) {
            return Err(format!(
                "second worker never imported a prepared emission: imports={}, sibling={}",
                second.engine.probe_cache_imports(),
                second.engine.probe_cached_entry(GuestPc(CODE + 256))
            ));
        }
        async_io::Timer::after(Duration::from_millis(4)).await;
        // Invalidate only the local entry and retain identical source bytes.
        // The second execution must then use the asynchronously prepared block.
        second.code(&words)?;
    }
    let (state, actual, _) = second.run(&other);
    if state != SYSCALL
        || actual.regs[0] != other_result.regs[0]
        || !actual.can_resume_same(&other_result)
    {
        return Err("batch-imported sibling changed native context".into());
    }
    eprintln!(
        "PASS cache compiled_bundle persistent_blob second_worker_import batch_native_publication full_context"
    );
    Ok(())
}

pub fn cache_performance(directory: &str) -> Result<(), String> {
    CachePerformance::run(directory)
}

pub fn branch_performance(iterations: u64) -> Result<(), String> {
    BranchPerformance::run(iterations)
}

pub fn algorithm_performance(cpu: usize, passes: usize) -> Result<(), String> {
    AlgorithmPerformance::run(cpu, passes)
}

pub fn region_loop_check() -> Result<(), String> {
    let harness = Harness::new("/unused")?;
    let mut input = GuestImage {
        tpidr: 0x123456789abc,
        pstate: 0xa0000000,
        ..Default::default()
    };
    for (i, reg) in input.regs.iter_mut().enumerate() {
        *reg = 0xa000 + i as u64;
    }
    for (i, vector) in input.vectors.iter_mut().enumerate() {
        *vector = [i as u8 + 1; 16];
    }
    harness.check_region_self_loop(&input)?;
    harness.check_static_loop_region(&input)
}

pub fn box64_performance(
    path: &str,
    cpu: usize,
    passes: usize,
    expected: u64,
) -> Result<(), String> {
    Box64Performance::run(path, cpu, passes, expected)
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.engine.stop();
    }
}

pub fn run(directory: &str) -> Result<String, String> {
    run_with_writer(directory, None)
}

pub fn run_with_writer(
    directory: &str,
    remote: Option<&mut CodeWriter<'_>>,
) -> Result<String, String> {
    let cross_process = remote.is_some();
    let mut local_write = |file: &File, offset: u64, bytes: &[u8]| {
        file.write_all_at(bytes, offset).map_err(|e| e.to_string())
    };
    // Android 应用的 stderr 不保证进入 logcat，保留 panic 位置和栈。
    static PANIC_LOG: std::sync::Once = std::sync::Once::new();
    PANIC_LOG.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            log::error!("{info}\n{}", std::backtrace::Backtrace::force_capture());
        }))
    });
    let mut harness = Harness::new(directory)?;
    sys::ExecutionFilter::probe_measure_syscalls().map_err(|error| error.to_string())?;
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
    log::info!("check=return_revalidation");
    harness.check_return_revalidation()?;
    log::info!("check=syscall_resume");
    harness.check_syscall_resume(&original)?;
    log::info!("check=syscall_handoff");
    harness.check_syscall_handoff(&original)?;
    log::info!("check=instruction_sync");
    harness.check_instruction_sync(&original, &mut local_write)?;
    log::info!("check=cache_maintenance");
    let cache_maintenance = harness.check_cache_maintenance(&original)?;
    log::info!("check=data_mapping");
    harness.check_data_mapping(&original)?;
    log::info!("check=ic_fault");
    let ic_fault = harness.check_ic_fault(&original)?;
    log::info!("check=restored_source");
    harness.check_restored_source(&original, remote.unwrap_or(&mut local_write))?;
    log::info!("check=guest_code_store");
    let write_aliases = harness.check_guest_code_store(&original)?;
    log::info!("check=ic_publication");
    let publication_race = harness.check_ic_publication(&original)?;
    log::info!("check=jit_reprotection");
    harness.check_jit_reprotection(&original)?;
    log::info!("check=exclusive_tls_pressure");
    harness.check_exclusive_tls_pressure(&original)?;
    harness.check_sp_destination_pin(&original)?;
    harness.check_general_exclusive(&original)?;
    harness.check_long_exclusive(&original)?;
    harness.check_loop_budget(&original)?;
    log::info!("check=indirect_fetch_faults");
    harness.check_indirect_fetch_faults(&original)?;
    log::info!("check=indirect_registers");
    harness.check_indirect_registers(&original)?;
    log::info!("check=translation_optimizations");
    harness.check_translation_optimizations(&original)?;
    harness.check_literal_base(&original)?;
    harness.check_mapped_loop_interrupt(&original)?;
    harness.check_fp_writeback(&original)?;
    log::info!("check=hot_regions");
    harness.check_hot_regions(&original)?;
    harness.check_hot_region_interrupt(&original)?;
    harness.check_region_layout(&original)?;
    log::info!("check=profile_sampling");
    harness.check_profile_sampling(&original)?;
    log::info!("check=hot_callee");
    harness.check_indirect_call_loop(&original)?;
    harness.check_hot_callee(&original)?;
    log::info!("check=native_continuations");
    harness.check_return_trace(&original)?;
    harness.check_native_continuations(&original)?;
    harness.check_return_copies(&original)?;
    log::info!("check=call_return_shapes");
    harness.check_call_return_shapes(&original)?;
    log::info!("check=late_link");
    harness.check_late_link(&original)?;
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
    // 编码31在这些非置标志算术中是XZR/WZR，不能成为地址基址，
    // 也不能被当作SP写回。完整现场应与只执行SVC时一致。
    let zero_destinations = [
        0x8b0003ff, // add xzr,xzr,x0
        0xcb0003ff, // sub xzr,xzr,x0
        0x8b5473ff, // add xzr,xzr,x20,lsr #28
        0x0b0003ff, // add wzr,wzr,w0
        0x4b0003ff, // sub wzr,wzr,w0
        0xd4000001,
    ];
    harness.code(&zero_destinations)?;
    let mut expected_zero = original.clone();
    expected_zero.pc = CODE + zero_destinations.len() as u64 * 4;
    let (state, actual_zero, _) = harness.run(&original);
    if state != SYSCALL
        || actual_zero.regs != expected_zero.regs
        || !actual_zero.can_resume_same(&expected_zero)
    {
        return Err(format!(
            "XZR/WZR算术改变完整现场: state={state} {}",
            image_difference(&actual_zero, &expected_zero)
        ));
    }
    let zero_emission = harness
        .engine
        .probe_emission(CODE)
        .ok_or("XZR/WZR算术没有已发布发射物")?;
    for (index, word) in zero_destinations[..zero_destinations.len() - 1]
        .iter()
        .enumerate()
    {
        let site = zero_emission
            .fault_recipes
            .iter()
            .find(|site| site.guest_pc.0 == CODE + index as u64 * 4)
            .ok_or("XZR/WZR算术缺少逐指令位置")?;
        if !zero_emission.code[site.start as usize / 4..site.end as usize / 4].contains(word) {
            return Err(format!("XZR/WZR算术被错误改写: {word:08x}"));
        }
    }
    let dit_supported = sys::hardware_capabilities() & (1 << 24) != 0;
    if dit_supported {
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
        let fault_address = DATA + 4096;
        if harness
            .sender
            .call(libc::SYS_munmap as u64, [fault_address, 4096, 0, 0, 0, 0])
            != 0
        {
            return Err("DIT故障探针解除数据页失败".into());
        }
        for (initial_dit, target_dit) in [(1 << 24, 0), (0, 1 << 24)] {
            for fault in [false, true] {
                let mut input = original.clone();
                input.pstate |= initial_dit;
                input.fpcr = 0x0100_0000;
                input.fpsr = 0x0800_0000;
                input.regs[1] = fault_address;
                input.regs[2] = target_dit;
                let words: &[u32] = if fault {
                    &[0xd51b42a2, 0xd53b42a3, 0xf9400020, 0xd4000001]
                } else {
                    &[0xd51b42a2, 0xd53b42a3, 0xd4000001]
                };
                harness.code(words)?;
                let mut expected = input.clone();
                expected.pc = CODE + if fault { 8 } else { 12 };
                expected.regs[3] = target_dit;
                expected.pstate = (expected.pstate & !(1 << 24)) | target_dit;
                let (state, actual, info) = harness.run(&input);
                if state != if fault { FAULT } else { SYSCALL }
                    || actual.regs != expected.regs
                    || !actual.can_resume_same(&expected)
                    || (fault
                        && (i32::from_ne_bytes(info[..4].try_into().unwrap()) != libc::SIGSEGV
                            || !matches!(
                                i32::from_ne_bytes(info[8..12].try_into().unwrap()),
                                1 | 2
                            )
                            || u64::from_ne_bytes(info[16..24].try_into().unwrap())
                                != fault_address))
                {
                    return Err(format!(
                        "DIT完整现场不一致: fault={fault} initial={initial_dit:#x} target={target_dit:#x} state={state} {}",
                        image_difference(&actual, &expected)
                    ));
                }
            }
        }
    }
    let dit_status = if dit_supported { "PASS" } else { "UNAVAILABLE" };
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
        return Err(format!(
            "固定低地址访存不一致: state={state}, x0={}, backing={}",
            image.regs[0],
            u64::from_ne_bytes(value)
        ));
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
    // 每个进程只有一份 guest 地址窗口。独立 Harness 复用该窗口，
    // 必须等主 Harness 停止，避免覆盖其仍需使用的 backing 映射。
    log::info!("check=profile_exclusive");
    Harness::check_profile_exclusive(directory, &original)?;
    log::info!("check=profile_budget");
    Harness::check_profile_budget(directory, &original)?;
    log::info!("check=return_overflow");
    Harness::check_return_overflow(directory, &original)?;
    Ok(format!(
        "{{\"result\":\"PASS\",\"capacity\":{},\"publication_mode\":\"{}\",\"differential_cases\":{},\"unavailable_cases\":{:?},\"interrupt_ns\":{},\"stop_ns\":{},\"cross_process_write\":{},\"dit_full_state\":\"{dit_status}\",\"cache_maintenance\":{cache_maintenance},\"ic_fault\":{ic_fault},\"write_aliases\":{write_aliases},\"publication_race\":{publication_race},\"checks\":[\"return_revalidation\",\"syscall_resume\",\"syscall_handoff\",\"instruction_sync\",\"cache_maintenance\",\"ic_fault\",\"guest_code_store\",\"late_rw_alias\",\"ic_publication\",\"jit_reprotection\",\"exclusive_tls_pressure\",\"exclusive_dynamic\",\"exclusive_cross_page\",\"exclusive_dynamic_cross_page\",\"exclusive_all_gpr_and_q\",\"long_exclusive\",\"loop_poll_budget\",\"indirect_fetch_faults\",\"indirect_registers\",\"translation_optimizations\",\"hot_regions\",\"hot_region_interrupt\",\"profile_sampling\",\"hot_callee\",\"native_continuations\",\"return_overflow\",\"profile_exclusive\",\"profile_budget\",\"call_return_shapes\",\"late_link\",\"full_state\",\"zero_register_arithmetic\",\"fetch_fault\",\"tpidr\",\"low_mapping\",\"migration\",\"publication_signal_sync\",\"stack_fault\",\"remap\",\"interrupt\",\"stop_running\"]}}",
        harness.engine.ready().capacity,
        harness.engine.probe_publication_mode(),
        differential.cases,
        differential.unavailable,
        interrupt_ns,
        stop_ns,
        cross_process
    ))
}
