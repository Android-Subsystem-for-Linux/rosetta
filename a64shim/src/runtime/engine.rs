//! 一个执行进程的原生引擎。Binder 只用于一次性引导和按需创建线程;
//! 执行线程取用和归还 task 仍使用上游 sysmsg 队列。
#![forbid(unsafe_code)]

use super::{
    asm::{self, Boundary},
    bootstrap::{Bootstrap, Ready},
    cache::CacheRuntime,
    control,
    memory::{FetchError, Memory},
    signal, sys,
};
use crate::{
    abi::{
        GuestPc, HostAddress, ThreadHandle,
        engine::EngineTlb,
        shm::{Context, FAULT, Queue, Region, SYSCALL, SyscallMessage, ThreadMessage},
    },
    arena::{
        lifecycle::{Block, BlockKey, ExecutableCache, Execution, Symbols},
        table::Geometry,
    },
    isa::{Base, Reg},
    translate::{
        CodeTier, Emission, EntryContract, RuntimeSymbol, SourceRange,
        block::{self, CompileError},
    },
};
use prost::Message;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

const MAX_BLOCK_WORDS: usize = 256;
const MAX_REGION_WORDS: usize = 4096;
const HWCAP_DIT: u64 = 1 << 24;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        os::{fd::IntoRawFd, unix::net::UnixStream},
    };

    #[test]
    fn region_selection_keeps_current_target_and_rejects_stale_cached_tiers() {
        let pc = GuestPc(0x10000);
        let sources = [
            SourceRange::new(GuestPc(0x11000), vec![0xd4000001]),
            SourceRange::new(GuestPc(0x12000), vec![0xd4000001]),
        ];
        let compile = |target| {
            let block::RegionCompilation::Ready(Some(emission)) = block::compile_region(
                pc,
                &[0xd61f0120],
                &sources,
                Some(GuestPc(target)),
                EntryContract::canonical(None),
                Geometry::for_capacity(1 << 40).unwrap(),
                false,
            )
            .unwrap() else {
                panic!("区域未生成")
            };
            Arc::new(*emission)
        };
        let old = compile(0x11000);
        let current = compile(0x12000);
        let mut plan = Optimization {
            source: Arc::clone(&old),
            preferred: Some(GuestPc(0x12000)),
            selected: CodeTier::Region,
            attempts: 2,
        };
        assert!(!plan.accepts(&old));
        assert!(plan.accepts(&current));
        let plain = block::compile(
            pc,
            &[0xd61f0120],
            EntryContract::canonical(None),
            Geometry::for_capacity(1 << 40).unwrap(),
        )
        .unwrap();
        assert!(!plan.accepts(&plain));
        plan.selected = CodeTier::Plain;
        assert!(plan.accepts(&plain));
        assert!(!plan.accepts(&current));
    }

    #[test]
    fn invalid_bootstrap_messages_release_all_transferred_descriptors() {
        for bytes in [vec![0x80], Bootstrap::default().encode_to_vec()] {
            let (memory, mut memory_peer) = UnixStream::pair().unwrap();
            let (control, mut control_peer) = UnixStream::pair().unwrap();
            let result = Engine::attach_hosted(
                bytes,
                vec![memory.into_raw_fd(), control.into_raw_fd()],
                0,
                "/invalid-bootstrap-test".into(),
            );
            assert!(matches!(
                result,
                Err(EngineError::Bootstrap(_)) | Err(EngineError::Configuration(_))
            ));
            assert_eq!(memory_peer.read(&mut [0]).unwrap(), 0);
            assert_eq!(control_peer.read(&mut [0]).unwrap(), 0);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("执行端配置: {0}")]
    Configuration(&'static str),
    #[error("执行端引导消息: {0}")]
    Bootstrap(#[from] prost::DecodeError),
    #[error("执行端 I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("执行端信号: {0}")]
    Signal(#[from] signal::SignalError),
    #[error("执行端缓存: {0}")]
    Cache(#[from] crate::arena::lifecycle::CacheError),
    #[error("执行端已经停止")]
    Stopped,
}

#[derive(Clone)]
struct Optimization {
    source: Arc<Emission>,
    preferred: Option<GuestPc>,
    selected: CodeTier,
    attempts: u8,
}

impl Optimization {
    fn accepts(&self, emission: &Emission) -> bool {
        self.source.source_words != emission.source_words
            || (self.selected == emission.tier
                && (self.selected != CodeTier::Region
                    || self.preferred == emission.preferred_target))
    }
}

struct StartGate {
    started: Mutex<bool>,
    ready: Condvar,
}
struct ExecutorThread {
    gate: Arc<StartGate>,
    join: Option<JoinHandle<()>>,
}
pub struct Engine {
    config: Bootstrap,
    memory: Mutex<Memory>,
    window: sys::GuestWindow,
    cache: Arc<ExecutableCache>,
    control: Option<Arc<control::ControlRuntime>>,
    persistent: Option<CacheRuntime>,
    syscall: SyscallMessage,
    syscall_tid: AtomicI32,
    syscall_join: Mutex<Option<JoinHandle<()>>>,
    queue: OnceLock<Arc<Queue>>,
    threads: Mutex<BTreeMap<u32, ExecutorThread>>,
    stop: AtomicBool,
    stop_serial: Mutex<()>,
    // 先置 paused 再取得缓存写闸;新进入者先检查同一把锁。
    paused: Mutex<u32>,
    resume: Condvar,
    mutation: Mutex<()>,
    reported_faults: AtomicU64,
    optimizations: Mutex<BTreeMap<BlockKey, Optimization>>,
    #[cfg(feature = "probe")]
    syscall_resumes: AtomicU64,
    #[cfg(feature = "probe")]
    syscall_switches: AtomicU64,
    #[cfg(feature = "probe")]
    code_write_faults: AtomicU64,
}

impl Engine {
    #[cfg(feature = "probe")]
    pub fn attach(
        config: Bootstrap,
        fds: Vec<i32>,
        data_dir: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>, EngineError> {
        Self::attach_inner(|| Ok(config), fds, None, data_dir)
    }

    pub fn attach_hosted(
        config: Vec<u8>,
        fds: Vec<i32>,
        trusted_uid: u32,
        data_dir: std::path::PathBuf,
    ) -> Result<Arc<Self>, EngineError> {
        Self::attach_inner(
            || Ok(Bootstrap::decode(config.as_slice())?),
            fds,
            Some(trusted_uid),
            Some(data_dir),
        )
    }

    fn attach_inner(
        config: impl FnOnce() -> Result<Bootstrap, EngineError>,
        fds: Vec<i32>,
        trusted_uid: Option<u32>,
        data_dir: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>, EngineError> {
        #[cfg(target_os = "android")]
        android_logger::init_once(
            android_logger::Config::default()
                .with_tag("a64shim")
                .with_max_level(if cfg!(feature = "probe") {
                    log::LevelFilter::Trace
                } else {
                    log::LevelFilter::Info
                }),
        );
        // 先接收所有权,配置和重复初始化的失败路径也会自动关闭 FD。
        let mut owned = sys::take_fds(fds)?;
        if owned.len() != if trusted_uid.is_some() { 2 } else { 1 } {
            return Err(EngineError::Configuration(
                "需要 memoryFile 与引导的 native D-Bus 端点",
            ));
        }
        if data_dir.as_ref().is_some_and(|path| {
            !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0)
        }) {
            return Err(EngineError::Configuration(
                "dataDir 必须是无 NUL 的绝对路径",
            ));
        }
        let config = config()?;
        config.validate().map_err(EngineError::Configuration)?;
        let control_fd = trusted_uid.map(|_| owned.pop().expect("控制 FD"));
        let file = Arc::new(owned.pop().expect("memoryFile FD"));
        let mappings = Arc::new(super::files::Table::seeded(
            config.memory_file_id as u64,
            config.memory_descriptor_id,
            Arc::clone(&file),
        )?);
        let control = trusted_uid
            .map(|uid| {
                control::ControlRuntime::start(
                    control_fd.expect("控制 FD"),
                    uid,
                    Arc::clone(&mappings),
                )
            })
            .transpose()?
            .map(Arc::new);
        let window =
            sys::reserve_window().ok_or(EngineError::Configuration("没有连续 guest 地址窗口"))?;
        if window.capacity < config.minimum_capacity {
            return Err(EngineError::Configuration("窗口小于该实例的逻辑容量承诺"));
        }
        signal::install()?;
        let message = Region::map_file(&*file, config.syscall_file_offset, 8192, true)
            .map_err(std::io::Error::from)?;
        let syscall = SyscallMessage::new(message).map_err(EngineError::Configuration)?;
        let memory = Memory::new(config, window, mappings)?;
        let cache = Arc::new(ExecutableCache::new(window.capacity)?);
        let persistent = data_dir.and_then(|directory| {
            match CacheRuntime::start(directory, window.capacity, config.hwcap1, config.hwcap2) {
                Ok(cache) => Some(cache),
                Err(error) => {
                    log::warn!("后台缓存不可用: {error}");
                    None
                }
            }
        });
        let engine = Arc::new(Self {
            config,
            memory: Mutex::new(memory),
            window,
            cache,
            control,
            persistent,
            syscall,
            syscall_tid: AtomicI32::new(0),
            syscall_join: Mutex::new(None),
            queue: OnceLock::new(),
            threads: Mutex::new(BTreeMap::new()),
            stop: AtomicBool::new(false),
            stop_serial: Mutex::new(()),
            paused: Mutex::new(0),
            resume: Condvar::new(),
            mutation: Mutex::new(()),
            reported_faults: AtomicU64::new(0),
            optimizations: Mutex::new(BTreeMap::new()),
            #[cfg(feature = "probe")]
            syscall_resumes: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            syscall_switches: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            code_write_faults: AtomicU64::new(0),
        });
        let (ready, reply) = mpsc::sync_channel(1);
        let service = Arc::clone(&engine);
        let join = thread::Builder::new()
            .name("a64-syscall".into())
            .spawn(move || {
                service
                    .syscall_tid
                    .store(sys::native_tid(), Ordering::Release);
                if ready.send(()).is_err() {
                    return;
                }
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| service.syscall_loop()))
                    .is_err()
                {
                    sys::fatal("syscall 服务线程发生 panic");
                }
            });
        let join = match join {
            Ok(join) => join,
            Err(error) => {
                engine.stop();
                return Err(error.into());
            }
        };
        *engine.syscall_join.lock().expect("syscall 线程表损坏") = Some(join);
        reply.recv().map_err(|_| EngineError::Stopped)?;
        Ok(engine)
    }

    #[cfg(feature = "probe")]
    pub fn probe_window(&self) -> (HostAddress, u64) {
        (self.window.base, self.window.capacity)
    }
    #[cfg(feature = "probe")]
    pub fn probe_file_count(&self) -> usize {
        self.memory.lock().expect("映射簿损坏").file_count()
    }
    #[cfg(feature = "probe")]
    pub fn probe_in_guest(&self, id: u32) -> bool {
        signal::guest_running(&self.cache, id)
    }
    #[cfg(feature = "probe")]
    pub fn probe_signal_synchronization(&self) -> Result<(), std::io::Error> {
        signal::probe_signal_synchronization(&self.cache)
    }
    #[cfg(feature = "probe")]
    pub fn probe_publication_mode(&self) -> &'static str {
        signal::publication_mode()
    }
    #[cfg(feature = "probe")]
    pub fn probe_syscall_paths(&self) -> (u64, u64) {
        (
            self.syscall_resumes.load(Ordering::Relaxed),
            self.syscall_switches.load(Ordering::Relaxed),
        )
    }
    #[cfg(feature = "probe")]
    pub fn probe_code_protection(&self, address: u64) -> (bool, u64) {
        (
            self.cache.protected().contains(address),
            self.code_write_faults.load(Ordering::Acquire),
        )
    }
    #[cfg(feature = "probe")]
    pub fn probe_source_word_count(&self, pc: u64) -> Option<usize> {
        self.cache
            .execution()
            .lookup(BlockKey::new(GuestPc(pc), crate::translate::ContractId(0)))
            .map(|block| block.emission.source_word_count())
    }

    #[cfg(feature = "probe")]
    pub fn probe_emission(&self, pc: u64) -> Option<Arc<Emission>> {
        self.cache
            .execution()
            .lookup(BlockKey::new(GuestPc(pc), crate::translate::ContractId(0)))
            .map(|block| Arc::clone(&block.emission))
    }

    #[cfg(feature = "probe")]
    pub fn probe_cache_imports(&self) -> u64 {
        self.persistent.as_ref().map_or(0, CacheRuntime::imports)
    }
    #[cfg(feature = "probe")]
    pub fn probe_cached_entry(&self, pc: GuestPc) -> bool {
        self.cache
            .execution()
            .lookup(BlockKey::new(pc, EntryContract::canonical(None).id))
            .is_some()
    }

    /// (已发布块, 发布时直连, 经入口槽的出口, 延迟直连)
    #[cfg(feature = "probe")]
    pub fn probe_link_counts(&self) -> (usize, u64, u64, u64) {
        self.cache.counts()
    }
    #[cfg(feature = "probe")]
    pub fn probe_publication(
        &self,
        emissions: Vec<crate::translate::Emission>,
        batch: bool,
    ) -> Result<u64, String> {
        let execution = self.cache.execution();
        {
            let mut memory = self.memory.lock().map_err(|e| e.to_string())?;
            for emission in &emissions {
                for (pc, words, _) in emission.source_ranges() {
                    memory
                        .protect_code(pc.0, words.len() as u64 * 4, self.cache.protected())
                        .map_err(|e| e.to_string())?;
                    if memory.fetch(pc, words.len()).map_err(|e| e.to_string())? != words {
                        return Err("publication benchmark source changed".into());
                    }
                }
            }
        }
        let start = std::time::Instant::now();
        if batch {
            execution
                .publish_batch(emissions, self)
                .map_err(|e| e.to_string())?;
        } else {
            for emission in emissions {
                execution
                    .publish(emission, self)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(start.elapsed().as_nanos() as u64)
    }
    #[cfg(feature = "probe")]
    pub fn probe_cache_group(&self, pc: GuestPc) -> Option<String> {
        let cache = self.persistent.as_ref()?;
        let (hash, words) = self.memory.lock().ok()?.cache_group(pc).ok()?;
        Some(cache.group(hash, words))
    }

    pub fn ready(&self) -> Ready {
        Ready {
            capacity: self.window.capacity,
            pid: sys::pid(),
            syscall_tid: self.syscall_tid.load(Ordering::Acquire),
        }
    }
    /// 创建线程时先返回真实 TID。sentry 完成上游共享栈/Msg 初始化后,
    /// 才通过 start_thread 开门;因此线程不读取半初始化协议区。
    pub fn create_thread(self: &Arc<Self>, id: u32) -> Result<i32, EngineError> {
        if let Some(control) = &self.control {
            control.ready()?;
        }
        let mut threads = self.threads.lock().expect("执行线程表损坏");
        if self.stop.load(Ordering::Acquire) {
            return Err(EngineError::Stopped);
        }
        if id >= self.config.maximum_threads || threads.contains_key(&id) {
            return Err(EngineError::Configuration("sysmsg 线程句柄重复或超出上限"));
        }
        let gate = Arc::new(StartGate {
            started: Mutex::new(false),
            ready: Condvar::new(),
        });
        let start = Arc::clone(&gate);
        let engine = Arc::clone(self);
        let (sender, receiver) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name(format!("a64-exec-{id}"))
            .spawn(move || {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    engine.executor_loop(id, start, sender)
                })) {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => sys::fatal(error),
                    Err(_) => sys::fatal("guest 执行线程发生 panic"),
                }
            })?;
        match receiver.recv() {
            Ok(Ok(tid)) => {
                threads.insert(
                    id,
                    ExecutorThread {
                        gate,
                        join: Some(join),
                    },
                );
                Ok(tid)
            }
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = join.join();
                Err(EngineError::Stopped)
            }
        }
    }

    pub fn start_thread(&self, id: u32) -> Result<(), EngineError> {
        if self.queue.get().is_none() {
            let queue = self
                .memory
                .lock()
                .expect("映射簿损坏")
                .queue()
                .map_err(EngineError::Configuration)?;
            let _ = self.queue.set(queue);
        }
        let threads = self.threads.lock().expect("执行线程表损坏");
        let executor = threads
            .get(&id)
            .ok_or(EngineError::Configuration("未知 sysmsg 句柄"))?;
        if self.stop.load(Ordering::Acquire) {
            return Err(EngineError::Stopped);
        }
        let mut started = executor.gate.started.lock().expect("线程启动闸损坏");
        if *started {
            return Err(EngineError::Configuration("执行线程已经启动"));
        }
        *started = true;
        executor.gate.ready.notify_one();
        Ok(())
    }

    fn executor_loop(
        self: &Arc<Self>,
        id: u32,
        gate: Arc<StartGate>,
        ready: mpsc::SyncSender<Result<i32, EngineError>>,
    ) -> Result<(), EngineError> {
        let tid = sys::native_tid();
        let priority = sys::syscall(
            libc::SYS_setpriority as u64,
            [
                libc::PRIO_PROCESS as u64,
                0,
                self.config.thread_priority as i64 as u64,
                0,
                0,
                0,
            ],
        );
        if priority < 0 {
            log::warn!("执行线程优先级调整失败: {}", -priority);
        }
        let mut tlb = Box::pin(EngineTlb::new(
            self.window.base.0,
            self.window.capacity,
            self.cache.root(),
            ThreadHandle {
                sysmsg_id: id,
                native_tid: tid,
            },
            asm::host_x18(),
        ));
        if self.config.hwcap1 & HWCAP_DIT != 0 {
            tlb.cpu_flags = crate::abi::engine::CPU_DIT;
        }
        let altstack = signal::AltStack::install();
        let _altstack = match altstack {
            Ok(stack) => stack,
            Err(error) => {
                let _ = ready.send(Err(error.into()));
                return Ok(());
            }
        };
        let registration = match signal::register(tlb.as_mut(), Arc::clone(&self.cache)) {
            Ok(registration) => registration,
            Err(error) => {
                let _ = ready.send(Err(error.into()));
                return Ok(());
            }
        };
        let tlb = registration.tlb();
        if let Err(error) = sys::ExecutionFilter::install() {
            let _ = ready.send(Err(error.into()));
            return Ok(());
        }
        if ready.send(Ok(tid)).is_err() {
            return Ok(());
        }
        let mut started = gate.started.lock().expect("线程启动闸损坏");
        while !*started && !self.stop.load(Ordering::Acquire) {
            started = gate.ready.wait(started).expect("线程启动闸损坏");
        }
        drop(started);
        if self.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let message_address =
            self.config.sysmsg_stack + u64::from(id) * self.config.per_thread_memory;
        let message = self
            .memory
            .lock()
            .expect("映射簿损坏")
            .private_view(message_address, self.config.per_thread_memory as usize)
            .map_err(EngineError::Configuration)?;
        let thread = ThreadMessage::new(
            message,
            (self.config.shared_stack_offset + self.config.message_offset) as usize,
            id,
            self.config.context_region,
        );
        let queue = self.queue.get().expect("start_thread 已建立队列");
        queue.register_thread();
        while let Some(context) = queue.wait(&thread, &self.stop) {
            self.execute_context(tlb, &thread, queue, context)?;
        }
        Ok(())
    }

    fn enter_execution(&self) -> Option<Execution<'_>> {
        let mut paused = self.paused.lock().expect("暂停闸损坏");
        while *paused != 0 && !self.stop.load(Ordering::Acquire) {
            paused = self.resume.wait(paused).expect("暂停闸损坏");
        }
        if self.stop.load(Ordering::Acquire) {
            return None;
        }
        let execution = self.cache.execution();
        drop(paused);
        Some(execution)
    }

    fn execute_context(
        &self,
        tlb: &EngineTlb,
        thread: &ThreadMessage,
        queue: &Arc<Queue>,
        context: Context,
    ) -> Result<(), EngineError> {
        let mut context = Some(context);
        let mut image = context.as_ref().unwrap().load_image();
        let mut contract = EntryContract::canonical(None);
        let mut restored = true;
        loop {
            let active = context.as_ref().expect("执行者拥有 context");
            if active.consume_interrupt() {
                tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                active.deposit(&image, libc::SIGCHLD);
                queue.complete(context.take().unwrap(), thread, FAULT);
                return Ok(());
            }
            let Some(guard) = self.enter_execution() else {
                return Ok(());
            };
            let mut execution = Some(guard);
            // 暂停等待期间也可能收到 sentry 中断。重新入场前再取一次,
            // 防止控制信号合并和 PAUSE 清位使共享中断留在零 syscall 循环。
            if active.consume_interrupt() {
                tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                active.deposit(&image, libc::SIGCHLD);
                queue.complete(context.take().unwrap(), thread, FAULT);
                return Ok(());
            }
            let block = match self.block(
                execution.as_ref().unwrap(),
                GuestPc(image.pc),
                contract,
                restored,
            ) {
                Ok(block) => block,
                Err(FetchError::Changed) => {
                    let stale = execution
                        .as_ref()
                        .unwrap()
                        .lookup(BlockKey::new(GuestPc(image.pc), contract.id));
                    execution.take();
                    if let Some(block) = stale {
                        self.revoke_source(
                            block.emission.guest_pc.0,
                            u64::from(block.emission.source_bytes),
                        );
                    }
                    contract = EntryContract::canonical(None);
                    restored = true;
                    continue;
                }
                Err(fetch) => {
                    let (signo, code) = match fetch {
                        FetchError::Alignment => (libc::SIGBUS, 1),
                        FetchError::Protection => (libc::SIGSEGV, 2),
                        FetchError::Missing => (libc::SIGSEGV, 1),
                        FetchError::Io(error) => return Err(error.into()),
                        FetchError::Changed => unreachable!("并发源码变化已处理"),
                    };
                    // ESR:取指异常,含转换、权限与对齐故障。
                    let error = (0x20u64 << 26)
                        | if signo == libc::SIGBUS {
                            0x21
                        } else if code == 2 {
                            0x0f
                        } else {
                            0x07
                        };
                    active.deposit_fault(&image, &asm::fault_info(signo, code, image.pc), error);
                    queue.complete(context.take().unwrap(), thread, FAULT);
                    return Ok(());
                }
            };
            let generation = execution.as_ref().unwrap().generation();
            if block.emission.entry.id.0 == 0 {
                tlb.branches
                    .prepare_target(generation, GuestPc(image.pc), block.address());
            } else {
                // 非 canonical 块不能作为间接入口;仍须撤掉上代提示。
                tlb.branches.synchronize(generation);
            }
            asm::prepare(tlb, &image, active, &block);
            // 冷路径已核对当前块；可变源码的直连仍进入校验前导。
            if let Some(offset) = block.emission.source_check_resume {
                tlb.resume_native
                    .store(block.address().0 + u64::from(offset), Ordering::Release);
            }
            thread.running();
            let mut pending_image = None;
            let mut syscall_handoff = || {
                // 先离开读侧,再交给 sentry。MapFile可以在 syscall
                // 等待期间取得写闸,不会与保留的原生入口帧循环等待。
                execution.take();
                let outgoing = context.take().expect("syscall 的唯一 context 所有者");
                let previous_id = outgoing.id();
                queue.complete(outgoing, thread, SYSCALL);
                let Some(incoming) = queue.wait(thread, &self.stop) else {
                    return false;
                };
                let incoming_image = incoming.load_image();
                let same =
                    previous_id == incoming.id() && asm::can_resume_same(tlb, &incoming_image);
                context = Some(incoming);
                pending_image = Some(incoming_image);
                if !same || context.as_ref().unwrap().interrupt() {
                    return false;
                }
                let Some(guard) = self.enter_execution() else {
                    return false;
                };
                let active = context.as_ref().unwrap();
                let image = pending_image.as_ref().unwrap();
                if active.interrupt() {
                    return false;
                }
                let Some(block) = guard.lookup(BlockKey::new(
                    GuestPc(image.pc),
                    crate::translate::ContractId(0),
                )) else {
                    return false;
                };
                if !self.entry_matches(&block).unwrap_or(false) {
                    return false;
                }
                tlb.branches
                    .prepare_target(guard.generation(), GuestPc(image.pc), block.address());
                asm::prepare_same(tlb, image, active, &block);
                if let Some(offset) = block.emission.source_check_resume {
                    tlb.resume_native
                        .store(block.address().0 + u64::from(offset), Ordering::Release);
                }
                thread.running();
                execution = Some(guard);
                pending_image = None;
                #[cfg(feature = "probe")]
                self.syscall_resumes.fetch_add(1, Ordering::Relaxed);
                true
            };
            let boundary = asm::run_with_syscalls(tlb, &mut syscall_handoff);
            if boundary == Boundary::Syscall {
                #[cfg(feature = "probe")]
                self.syscall_switches.fetch_add(1, Ordering::Relaxed);
                execution.take();
                if context.is_none() {
                    return Ok(());
                }
                image = pending_image.take().expect("已领取的 context 完整现场");
                contract = EntryContract::canonical(None);
                restored = true;
                continue;
            }
            image = asm::image(tlb);
            execution.take();
            let active = context.as_ref().expect("边界返回后仍拥有 context");
            restored = false;
            match boundary {
                Boundary::Dispatch | Boundary::Switch => {
                    contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
                }
                Boundary::SourceCheck => {
                    contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
                    restored = true;
                }
                Boundary::Profile => {
                    self.profile_finished(tlb);
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::InstructionSync => {
                    // ISB 后的恢复块可能只是跳转；同页的旧目的块及其
                    // 直连前驱也须撤销。范围仅限当前源码页，不扫描源码。
                    self.revoke_source(image.pc & !4095, 4096);
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::Syscall => unreachable!("syscall 已在汇编直接交接"),
                Boundary::Fault => {
                    if tlb.code_write_fault.swap(0, Ordering::AcqRel) != 0 {
                        let (info, _) = asm::signal_state(tlb);
                        let address =
                            u64::from_ne_bytes(info[16..24].try_into().expect("故障地址"));
                        self.allow_code_write(address)?;
                        contract = EntryContract::canonical(None);
                        restored = true;
                        continue;
                    }
                    if tlb.fault_signo.load(Ordering::Acquire) != 0 {
                        let (info, error) = asm::signal_state(tlb);
                        let signo = tlb.fault_signo.load(Ordering::Relaxed);
                        // 多数 guest 故障是交给 sentry 的正常按需分页;读源码和格式化
                        // 寄存器只在诊断日志级别下进行。
                        if signo != libc::SIGCHLD as u32
                            && log::log_enabled!(log::Level::Debug)
                            && self.reported_faults.fetch_add(1, Ordering::Relaxed) < 65_536
                        {
                            let words = self
                                .memory
                                .lock()
                                .expect("映射簿损坏")
                                .fetch(GuestPc(image.pc), 4);
                            log::debug!(
                                "guest fault pc={:#x} sp={:#x} signo={} esr={:#x} address={:#x} source={:x?} regs={:x?}",
                                image.pc,
                                image.sp,
                                signo,
                                error,
                                u64::from_ne_bytes(info[16..24].try_into().expect("故障地址")),
                                words,
                                image.regs
                            );
                        }
                        active.deposit_fault(&image, &info, error);
                    } else {
                        active.deposit_fault(
                            &image,
                            &asm::fault_info(libc::SIGILL, 1, image.pc),
                            0,
                        );
                    }
                    queue.complete(context.take().unwrap(), thread, FAULT);
                    return Ok(());
                }
                Boundary::Safepoint => {
                    if tlb.pending.load(Ordering::Acquire) & signal::STOP != 0 {
                        return Ok(());
                    }
                    if active.consume_interrupt() {
                        tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                        active.deposit(&image, libc::SIGCHLD);
                        queue.complete(context.take().unwrap(), thread, FAULT);
                        return Ok(());
                    }
                    tlb.pending.fetch_and(!signal::INTERRUPT, Ordering::AcqRel);
                    contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
                    restored = true;
                }
                Boundary::CacheInvalidate => {
                    let target = asm::cache_target(tlb);
                    self.mutate(target.0 & !4095, 4096, |_| 0);
                    contract = EntryContract::canonical(None);
                    restored = true;
                }
                Boundary::Stop => return Err(EngineError::Stopped),
            }
        }
    }

    fn block(
        &self,
        execution: &Execution<'_>,
        pc: GuestPc,
        entry: EntryContract,
        restored: bool,
    ) -> Result<Arc<Block>, FetchError> {
        if let Some(block) = execution.lookup(BlockKey::new(pc, entry.id)) {
            let checked = block.emission.source_check_resume.is_some();
            let policy =
                Self::source_policy(&self.memory.lock().expect("映射簿损坏"), &block.emission);
            if policy != checked || ((restored || checked) && !self.entry_matches(&block)?) {
                return Err(FetchError::Changed);
            }
            return Ok(block);
        }
        let words = self
            .memory
            .lock()
            .expect("映射簿损坏")
            .fetch(pc, MAX_BLOCK_WORDS)?;
        let mut source = block::DecodedBlock::new(pc, words);
        while let Some(required) = source.required_words().filter(|required| {
            *required > source.available_words() && *required <= MAX_REGION_WORDS
        }) {
            let expanded = self.memory.lock().expect("映射簿损坏").fetch(
                pc,
                required
                    .max(source.available_words().saturating_mul(2))
                    .min(MAX_REGION_WORDS),
            )?;
            if expanded.len() <= source.available_words() {
                break;
            }
            source.replace(expanded);
        }
        let group = self
            .persistent
            .as_ref()
            .filter(|_| CacheRuntime::admitted(source.words().len()) || source.profiling_eligible())
            .and_then(|cache| {
                self.memory
                    .lock()
                    .expect("映射簿损坏")
                    .cache_group(pc)
                    .ok()
                    .map(|(fingerprint, count)| cache.group(fingerprint, count))
            });
        if let (Some(cache), Some(group)) = (&self.persistent, &group) {
            cache.prefetch(group);
        }
        let geometry = Geometry::for_capacity(self.window.capacity).expect("已建立跳转表");
        let key = BlockKey::new(pc, entry.id);
        let optimization = {
            let mut plans = self.optimizations.lock().expect("区域选型损坏");
            if plans
                .get(&key)
                .is_some_and(|plan| plan.source.source_words != source.words())
            {
                plans.remove(&key);
            }
            plans.get(&key).cloned()
        };
        let mut force_checked = false;
        loop {
            let check_source = force_checked
                || self
                    .memory
                    .lock()
                    .expect("映射簿损坏")
                    .requires_source_check(pc.0, source.words().len() as u64 * 4);
            let prepared =
                self.persistent
                    .as_ref()
                    .zip(group.as_deref())
                    .and_then(|(cache, group)| {
                        cache.candidate(
                            group,
                            pc,
                            entry,
                            check_source,
                            source.words(),
                            |emission| {
                                // 动态选型不持久化；旧Plain不能阻止新执行端重新采样。
                                if optimization.is_none()
                                    && source.profiling_eligible()
                                    && emission.tier == CodeTier::Plain
                                {
                                    return false;
                                }
                                if optimization
                                    .as_ref()
                                    .is_some_and(|plan| !plan.accepts(emission))
                                {
                                    return false;
                                }
                                Self::emission_matches(
                                    &self.memory.lock().expect("映射簿损坏"),
                                    emission,
                                )
                                .unwrap_or(false)
                            },
                        )
                    });
            let imported = prepared.is_some();
            let emission = match if let Some(emission) = prepared {
                Ok(emission)
            } else if let Some(plan) = &optimization {
                if let Some(emission) = (plan.selected == CodeTier::Region)
                    .then(|| {
                        self.hot_region(
                            pc,
                            source.words(),
                            plan.preferred,
                            entry,
                            geometry,
                            check_source,
                        )
                    })
                    .flatten()
                {
                    Ok(emission)
                } else {
                    if plan.selected == CodeTier::Profiling {
                        source.compile_profiled(entry, geometry, check_source)
                    } else {
                        source.compile(entry, geometry, check_source)
                    }
                }
            } else {
                source.compile_profiled(entry, geometry, check_source)
            } {
                Ok(emission) => emission,
                Err(CompileError::Registers) if source.words().len() > 1 => {
                    source.truncate(source.words().len() / 2);
                    continue;
                }
                Err(error) => {
                    log::error!(
                        "DBT compile failure pc={:#x} contract={} words={:x?}",
                        pc.0,
                        entry.id.0,
                        source.words()
                    );
                    sys::fatal(error)
                }
            };
            {
                let mut memory = self.memory.lock().expect("映射簿损坏");
                for (range_pc, words, _) in emission.source_ranges() {
                    memory.protect_code(
                        range_pc.0,
                        words.len() as u64 * 4,
                        self.cache.protected(),
                    )?;
                    if memory.fetch(range_pc, words.len())? != words {
                        return Err(FetchError::Changed);
                    }
                }
                let policy = Self::source_policy(&memory, &emission);
                if policy != emission.source_check_resume.is_some() {
                    force_checked = policy;
                    continue;
                }
            }
            let mut emissions = vec![emission];
            if let (Some(cache), Some(group)) = (&self.persistent, &group) {
                let mut code_bytes = emissions[0].code.len() * 4;
                let mut keys = std::collections::BTreeSet::from([BlockKey::new(pc, entry.id)]);
                let mut memory = self.memory.lock().expect("映射簿损坏");
                for candidate in cache.candidates(group, pc) {
                    let key = BlockKey::new(candidate.guest_pc, candidate.entry.id);
                    if emissions.len() == 64 || code_bytes + candidate.code.len() * 4 + 16 > 1 << 20
                    {
                        break;
                    }
                    if keys.contains(&key) || execution.lookup(key).is_some() {
                        continue;
                    }
                    {
                        let plans = self.optimizations.lock().expect("区域选型损坏");
                        if plans.get(&key).map_or_else(
                            || {
                                candidate.tier == CodeTier::Plain
                                    && block::DecodedBlock::new(
                                        candidate.guest_pc,
                                        candidate.source_words.as_slice(),
                                    )
                                    .profiling_eligible()
                            },
                            |plan| !plan.accepts(&candidate),
                        ) {
                            continue;
                        }
                    }
                    if !Self::emission_matches(&memory, &candidate).unwrap_or(false) {
                        continue;
                    }
                    let protected = candidate.source_ranges().all(|(pc, words, _)| {
                        memory
                            .protect_code(pc.0, words.len() as u64 * 4, self.cache.protected())
                            .is_ok()
                    });
                    if !protected || !Self::emission_matches(&memory, &candidate).unwrap_or(false) {
                        continue;
                    }
                    keys.insert(key);
                    code_bytes += candidate.code.len() * 4 + 16;
                    emissions.push(candidate);
                }
            }
            let extra_imports = emissions.len() - 1;
            let block = match execution.publish_batch(emissions, self) {
                Ok(mut blocks) => blocks.remove(0),
                Err(crate::arena::lifecycle::CacheError::Changed) => {
                    return Err(FetchError::Changed);
                }
                Err(error) => sys::fatal(error),
            };
            if let (Some(cache), Some(group)) = (&self.persistent, &group) {
                if imported {
                    cache.imported();
                } else {
                    cache.store(group, &block.emission);
                }
                for _ in 0..extra_imports {
                    cache.imported();
                }
            }
            if let Some(plan) = self
                .optimizations
                .lock()
                .expect("区域选型损坏")
                .get_mut(&key)
                && (block.emission.tier == CodeTier::Region || plan.source.tier != CodeTier::Region)
            {
                plan.source = Arc::clone(&block.emission);
            }
            return Ok(block);
        }
    }

    fn entry_matches(&self, block: &Block) -> Result<bool, FetchError> {
        Self::emission_matches(&self.memory.lock().expect("映射簿损坏"), &block.emission)
    }

    fn source_policy(memory: &Memory, emission: &Emission) -> bool {
        emission
            .source_ranges()
            .any(|(pc, words, _)| memory.requires_source_check(pc.0, words.len() as u64 * 4))
    }
    fn emission_matches(memory: &Memory, emission: &Emission) -> Result<bool, FetchError> {
        if Self::source_policy(memory, emission) != emission.source_check_resume.is_some() {
            return Ok(false);
        }
        for (pc, words, _) in emission.source_ranges() {
            if memory.fetch(pc, words.len())? != words {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn hot_region(
        &self,
        pc: GuestPc,
        words: &[u32],
        preferred: Option<GuestPc>,
        entry: EntryContract,
        geometry: Geometry,
        checked: bool,
    ) -> Option<Emission> {
        let memory = self.memory.lock().expect("映射簿损坏");
        let mut sources = Vec::new();
        for _ in 0..MAX_BLOCK_WORDS {
            match block::compile_region(pc, words, &sources, preferred, entry, geometry, checked)
                .ok()?
            {
                block::RegionCompilation::NeedSource(target) => {
                    let words = memory.fetch(target, MAX_BLOCK_WORDS).ok()?;
                    if words.is_empty()
                        || sources
                            .iter()
                            .any(|source: &SourceRange| source.pc == target)
                    {
                        return None;
                    }
                    sources.push(SourceRange::new(target, words));
                }
                block::RegionCompilation::Ready(emission) => {
                    return emission.map(|emission| *emission);
                }
            }
        }
        None
    }
    fn profile_finished(&self, tlb: &EngineTlb) {
        let (identity, target, samples, hits) = asm::profile_snapshot(tlb);
        if samples != 64 {
            return;
        }
        // 与失效使用同一编排锁；旧采样不得在失效后重新写回选型。
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        let block = { self.cache.execution().lookup_id(identity) };
        let Some(block) = block else {
            return;
        };
        if !self.entry_matches(&block).unwrap_or(false) {
            return;
        }
        let key = block.key();
        let mut plans = self.optimizations.lock().expect("区域选型损坏");
        let attempts = plans
            .get(&key)
            .map_or(u8::from(block.emission.tier == CodeTier::Region), |plan| {
                plan.attempts
            });
        let (selected, attempts, preferred) = match block.emission.tier {
            CodeTier::Profiling if hits >= 58 && attempts < 2 => {
                (CodeTier::Region, attempts + 1, Some(GuestPc(target)))
            }
            CodeTier::Region if attempts < 2 => (CodeTier::Profiling, attempts, None),
            _ => (CodeTier::Plain, attempts, None),
        };
        plans.insert(
            key,
            Optimization {
                source: Arc::clone(&block.emission),
                selected,
                attempts,
                preferred,
            },
        );
        drop(plans);
        self.pause();
        self.cache.mutation().invalidate(
            block.emission.guest_pc,
            u64::from(block.emission.source_bytes),
        );
        self.unpause();
    }
    fn forget_optimizations(&self, start: u64, length: u64) {
        self.optimizations
            .lock()
            .expect("区域选型损坏")
            .retain(|_, plan| !plan.source.source_overlaps(GuestPc(start), length));
    }

    fn revoke_source(&self, start: u64, length: u64) {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let mutation = self.cache.mutation();
        let mut memory = self.memory.lock().expect("映射簿损坏");
        for (address, bytes) in memory.aliases(start, length) {
            memory.forget_cache_group(address, bytes);
            self.forget_optimizations(address, bytes);
            mutation.invalidate(GuestPc(address), bytes);
        }
        drop(memory);
        drop(mutation);
        self.unpause();
    }

    fn mutate(&self, start: u64, length: u64, operation: impl FnOnce(&mut Memory) -> i64) -> i64 {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let mutation = self.cache.mutation();
        let mut memory = self.memory.lock().expect("映射簿损坏");
        for (address, bytes) in memory.aliases(start, length) {
            memory.forget_cache_group(address, bytes);
            self.forget_optimizations(address, bytes);
            mutation.invalidate(GuestPc(address), bytes);
        }
        let result = match memory.clear_code_protection(start, length, self.cache.protected()) {
            Ok(()) => {
                memory.finish_code_write(start, length);
                operation(&mut memory)
            }
            Err(error) => -i64::from(error.raw_os_error().unwrap_or(libc::EIO)),
        };
        drop(memory);
        drop(mutation);
        self.unpause();
        result
    }

    fn allow_code_write(&self, address: u64) -> Result<(), EngineError> {
        let _serial = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let result = {
            let mutation = self.cache.mutation();
            let mut memory = self.memory.lock().expect("映射簿损坏");
            memory
                .code_write_fault(address, self.cache.protected())
                .map(|aliases| {
                    for (pc, bytes) in aliases {
                        self.forget_optimizations(pc, bytes);
                        mutation.invalidate(GuestPc(pc), bytes);
                    }
                })
        };
        self.unpause();
        result?;
        #[cfg(feature = "probe")]
        self.code_write_faults.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn pause(&self) {
        let mut count = self.paused.lock().expect("暂停闸损坏");
        *count = count.checked_add(1).expect("暂停租约计数溢出");
        signal::request(&self.cache, signal::PAUSE);
    }
    fn unpause(&self) {
        let mut count = self.paused.lock().expect("暂停闸损坏");
        assert!(*count != 0, "重复归还暂停租约");
        *count -= 1;
        if *count == 0 {
            signal::clear(&self.cache, signal::PAUSE);
            self.resume.notify_all();
        }
    }

    fn syscall_loop(&self) {
        let mut sequence = 1u32;
        while let Some(request) = self.syscall.wait(sequence, &self.stop) {
            let args = request.arguments;
            let result = match request.number as libc::c_long {
                libc::SYS_mmap => self.mutate(args[0], args[1], |memory| memory.map(args)),
                libc::SYS_munmap => {
                    let projected = self
                        .memory
                        .lock()
                        .expect("映射簿损坏")
                        .projected_unmap_length(args[0], args[1]);

                    self.mutate(args[0], projected, |memory| memory.unmap(args[0], args[1]))
                }
                libc::SYS_mprotect => self.mutate(args[0], args[1], |memory| {
                    memory.protect(args[0], args[1], args[2])
                }),
                // membarrier 的参数不含 guest 指针,仅承担宿主内存屏障。
                libc::SYS_membarrier => sys::syscall(request.number, args),
                _ => -i64::from(libc::ENOSYS),
            };
            self.syscall.respond(result, &self.stop);
            sequence = request.sequence.wrapping_add(1);
        }
    }

    pub fn stop(&self) {
        // 并发 Binder/析构调用不能因 stop 已置位就提前报告清理完成。
        // 所有返回者都等待线程和观察者的同一次回收。
        let _serial = self.stop_serial.lock().expect("停止编排锁损坏");
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        signal::request(&self.cache, signal::STOP);
        let tid = self.syscall_tid.load(Ordering::Acquire);
        if tid > 0 {
            sys::syscall(
                libc::SYS_tgkill as u64,
                [sys::pid() as u64, tid as u64, libc::SIGCHLD as u64, 0, 0, 0],
            );
        }
        self.syscall.stop_waiter();
        if let Some(queue) = self.queue.get() {
            queue.stop_waiters();
        }
        {
            let _paused = self.paused.lock().expect("暂停闸损坏");
            self.resume.notify_all();
        }
        let mut threads = self.threads.lock().expect("执行线程表损坏");
        for executor in threads.values() {
            let _started = executor.gate.started.lock().expect("线程启动闸损坏");
            executor.gate.ready.notify_all();
        }
        let joins: Vec<JoinHandle<()>> = threads
            .values_mut()
            .filter_map(|executor| executor.join.take())
            .collect();
        drop(threads);
        for join in joins {
            let _ = join.join();
        }
        if let Some(join) = self.syscall_join.lock().expect("syscall 线程表损坏").take() {
            let _ = join.join();
        }
        if let Some(cache) = &self.persistent {
            cache.stop();
        }
        if let Some(control) = &self.control {
            control.stop();
        }
    }
}

impl Symbols for Engine {
    fn synchronize_publication(&self) -> Result<(), std::io::Error> {
        signal::synchronize_publication(&self.cache)
    }
    fn window_base(&self) -> u64 {
        self.window.base.0
    }
    fn address(&self, symbol: RuntimeSymbol) -> Option<HostAddress> {
        asm::symbol(symbol)
    }
}

impl Engine {
    fn contract_for(id: u32) -> Result<EntryContract, EngineError> {
        let pin = match id {
            0 => None,
            1..=31 => Some(Base::Gpr(Reg::new(id as u8 - 1).expect("契约寄存器"))),
            32 => Some(Base::Sp),
            _ => return Err(EngineError::Configuration("生成码返回了未知入口契约")),
        };
        Ok(EntryContract::canonical(pin))
    }
}
