//! 一个执行进程的原生引擎。Binder 只用于一次性引导和按需创建线程;
//! 执行线程取用和归还 task 仍使用上游 sysmsg 队列。
#![forbid(unsafe_code)]

use super::{
    asm::{self, Boundary},
    bootstrap::{Bootstrap, Ready},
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
        cache::{CacheKey, DiskKey, DiskCache},
        lifecycle::{Block, BlockKey, ExecutableCache, Execution, Symbols},
        table::Geometry,
    },
    isa::{Base, Reg},
    translate::{
        Emission, EntryContract, RuntimeSymbol,
        block::{self, CompileError},
    },
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const MAX_BLOCK_WORDS: usize = 256;
const MAX_REGION_WORDS: usize = 4096;
const HWCAP_DIT: u64 = 1 << 24;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("执行端配置: {0}")]
    Configuration(&'static str),
    #[error("执行端 I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("执行端信号: {0}")]
    Signal(#[from] signal::SignalError),
    #[error("执行端缓存: {0}")]
    Cache(#[from] crate::arena::lifecycle::CacheError),
    #[error("执行端已经停止")]
    Stopped,
}

struct StartGate {
    started: Mutex<bool>,
    ready: Condvar,
}
struct ExecutorThread {
    gate: Arc<StartGate>,
    join: Option<JoinHandle<()>>,
}
struct DiskWriter {
    sender: Option<mpsc::SyncSender<(DiskKey, Arc<Emission>)>>,
    join: Option<JoinHandle<()>>,
}
pub struct Engine {
    config: Bootstrap,
    memory: Mutex<Memory>,
    window: sys::GuestWindow,
    cache: Arc<ExecutableCache>,
    context_caches: Vec<OnceLock<Arc<crate::abi::context_cache::ContextCache>>>,
    disk: Arc<DiskCache>,
    control: Option<sys::ControlRuntime>,
    writer: Mutex<DiskWriter>,
    syscall: SyscallMessage,
    syscall_tid: AtomicI32,
    syscall_join: Mutex<Option<JoinHandle<()>>>,
    peer_wakeup: std::os::fd::OwnedFd,
    peer_join: Mutex<Option<JoinHandle<()>>>,
    source_join: Mutex<Option<JoinHandle<()>>>,
    source_wait: Mutex<()>,
    source_wake: Condvar,
    queue: OnceLock<Arc<Queue>>,
    threads: Mutex<BTreeMap<u32, ExecutorThread>>,
    stop: AtomicBool,
    stop_serial: Mutex<()>,
    // 先置 paused 再取得缓存写闸;新进入者先检查同一把锁。
    paused: Mutex<u32>,
    resume: Condvar,
    mutation: Mutex<()>,
    metrics: super::metrics::Metrics,
    reported_faults: AtomicU64,
    #[cfg(feature = "probe")]
    syscall_resumes: AtomicU64,
    #[cfg(feature = "probe")]
    syscall_switches: AtomicU64,
    #[cfg(feature = "probe")]
    code_write_faults: AtomicU64,
    #[cfg(feature = "probe")]
    source_checks: AtomicU64,
    #[cfg(feature = "probe")]
    source_observer_paused: Mutex<bool>,
}

impl Engine {
    #[cfg(feature = "probe")]
    pub fn attach(config: Bootstrap, fds: Vec<i32>) -> Result<Arc<Self>, EngineError> {
        let owned = sys::take_fds(fds)?;
        let disk = DiskCache::new(std::path::PathBuf::from(&config.cache_directory), 256 << 20, 24)
            .map_err(|error| EngineError::Io(std::io::Error::other(error)))?;
        Self::attach_inner(config, owned.into_iter().map(std::os::fd::IntoRawFd::into_raw_fd).collect(), None, disk)
    }

    pub fn attach_hosted(config: Bootstrap, fds: Vec<i32>, trusted_uid: u32,
        host: Arc<dyn crate::CacheHost>) -> Result<Arc<Self>, EngineError> {
        Self::attach_inner(config, fds, Some(trusted_uid), DiskCache::hosted(host, 24))
    }

    fn attach_inner(config: Bootstrap, fds: Vec<i32>, trusted_uid: Option<u32>,
        disk: DiskCache) -> Result<Arc<Self>, EngineError> {
        #[cfg(target_os = "android")]
        let _ = android_log::init("a64shim");
        // 先接收所有权,配置和重复初始化的失败路径也会自动关闭 FD。
        let mut owned = sys::take_fds(fds)?;
        if owned.len() != if trusted_uid.is_some() { 3 } else { 2 } {
            return Err(EngineError::Configuration("需要 memoryFile 和有序 FD 通道"));
        }
        config.validate().map_err(EngineError::Configuration)?;
        let control = trusted_uid.map(|uid| {
            sys::ControlRuntime::start(owned.pop().expect("控制 FD"), uid)
        }).transpose()?;
        let courier = Arc::new(owned.pop().expect("通道 FD"));
        let file = Arc::new(owned.pop().expect("memoryFile FD"));
        if !trusted_uid.map_or_else(|| sys::peer_same_uid(&courier), |uid| sys::peer_created_by(&courier, uid)) {
            return Err(EngineError::Configuration("FD 通道的对端 UID 不匹配"));
        }
        let window =
            sys::reserve_window().ok_or(EngineError::Configuration("没有连续 guest 地址窗口"))?;
        if window.capacity < config.minimum_capacity {
            return Err(EngineError::Configuration("窗口小于该实例的逻辑容量承诺"));
        }
        signal::install()?;
        let message = Region::map_file(&*file, config.syscall_file_offset, 8192, true)
            .map_err(std::io::Error::from)?;
        let syscall = SyscallMessage::new(message).map_err(EngineError::Configuration)?;
        let memory = Memory::new(config.clone(), window, file, Arc::clone(&courier))?;
        let cache = Arc::new(ExecutableCache::new(window.capacity)?);
        let disk = Arc::new(disk);
        let (sender, receiver) = mpsc::sync_channel::<(DiskKey, Arc<Emission>)>(256);
        let disk_worker = Arc::clone(&disk);
        let writer = thread::Builder::new()
            .name("a64-cache".into())
            .spawn(move || {
                while let Ok(first) = receiver.recv() {
                    let mut batch = vec![first];
                    batch.extend(receiver.try_iter().take(15));
                    if let Err(error) = disk_worker.store_batch(
                        batch
                            .iter()
                            .map(|(key, emission)| (*key, emission)),
                    ) {
                        log::warn!("DBT 磁盘缓存写入失败: {error}");
                    }
                }
            })?;
        let engine = Arc::new(Self {
            config,
            memory: Mutex::new(memory),
            window,
            cache,
            context_caches: (0..crate::abi::shm::CONTEXTS)
                .map(|_| OnceLock::new())
                .collect(),
            disk,
            control,
            writer: Mutex::new(DiskWriter {
                sender: Some(sender),
                join: Some(writer),
            }),
            syscall,
            syscall_tid: AtomicI32::new(0),
            syscall_join: Mutex::new(None),
            peer_wakeup: sys::watch_wakeup_fd()?,
            peer_join: Mutex::new(None),
            source_join: Mutex::new(None),
            source_wait: Mutex::new(()),
            source_wake: Condvar::new(),
            queue: OnceLock::new(),
            threads: Mutex::new(BTreeMap::new()),
            stop: AtomicBool::new(false),
            stop_serial: Mutex::new(()),
            paused: Mutex::new(0),
            resume: Condvar::new(),
            mutation: Mutex::new(()),
            metrics: super::metrics::Metrics::default(),
            reported_faults: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            syscall_resumes: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            syscall_switches: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            code_write_faults: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            source_checks: AtomicU64::new(0),
            #[cfg(feature = "probe")]
            source_observer_paused: Mutex::new(false),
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
        let observer = Arc::clone(&engine);
        let watch = thread::Builder::new()
            .name("a64-sentry-watch".into())
            .spawn(move || {
                if sys::wait_peer_death(&courier, &observer.peer_wakeup, &observer.stop) {
                    // 控制端已消失,继续等待共享队列或写入租约无法恢复。
                    // 结束真实 worker PID,使 AMS/Binder 和 sentry HUP 一致。
                    sys::fatal("sentry FD 通道已关闭");
                }
            });
        match watch {
            Ok(join) => *engine.peer_join.lock().expect("死亡观察线程表损坏") = Some(join),
            Err(error) => {
                engine.stop();
                return Err(error.into());
            }
        }
        let observer = Arc::clone(&engine);
        let watch = thread::Builder::new()
            .name("a64-source-watch".into())
            .spawn(move || {
                let mut cursor = 0u64;
                while !observer.stop.load(Ordering::Acquire) {
                    // 探针可只关闭周期观察,以证明 guest 同步边界本身
                    // 能更新缓存。锁覆盖一次扫描,避免残留扫描误报通过。
                    #[cfg(feature = "probe")]
                    let paused = observer.source_observer_paused.lock().expect("观察探针锁损坏");
                    #[cfg(feature = "probe")]
                    if !*paused {
                        observer.refresh_sources_batch(Some(&mut cursor)).unwrap_or_else(|error| sys::fatal(error));
                    }
                    #[cfg(not(feature = "probe"))]
                    observer.refresh_sources_batch(Some(&mut cursor)).unwrap_or_else(|error| sys::fatal(error));
                    #[cfg(feature = "probe")]
                    drop(paused);
                    let wait = observer.source_wait.lock().expect("源码观察等待锁损坏");
                    if observer.stop.load(Ordering::Acquire) { break; }
                    let _ = observer.source_wake.wait_timeout(wait, Duration::from_millis(1)).expect("源码观察等待锁损坏");
                }
            });
        match watch {
            Ok(join) => *engine.source_join.lock().expect("源码观察线程表损坏") = Some(join),
            Err(error) => { engine.stop(); return Err(error.into()); }
        }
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
        (self.cache.protected().contains(address), self.code_write_faults.load(Ordering::Acquire))
    }
    #[cfg(feature = "probe")]
    pub fn probe_source_checks(&self) -> u64 { self.source_checks.load(Ordering::Acquire) }
    #[cfg(feature = "probe")]
    pub fn probe_source_word_count(&self, pc: u64) -> Option<usize> {
        self.cache.execution().lookup(BlockKey::new(GuestPc(pc), crate::translate::ContractId(0)))
            .map(|block| block.emission.source_words.len())
    }
    #[cfg(feature = "probe")]
    pub fn probe_pause_source_observer(&self, paused: bool) {
        *self.source_observer_paused.lock().expect("观察探针锁损坏") = paused;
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
        if let Some(control) = &self.control { control.ready()?; }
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
        let priority = sys::syscall(libc::SYS_setpriority as u64,
            [libc::PRIO_PROCESS as u64, 0, self.config.thread_priority as i64 as u64, 0, 0, 0]);
        if priority < 0 { log::warn!("执行线程优先级调整失败: {}", -priority); }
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
        // 包含 ptrace 等停住任务后的树外写入。不能只核对入口块,
        // 后继的不可变直连链也可能命中被改写的源码。
        self.refresh_sources()?;
        let mut context = Some(context);
        let mut context_cache = Arc::clone(
            self.context_caches[context.as_ref().unwrap().id().0 as usize]
                .get_or_init(|| Arc::new(crate::abi::context_cache::ContextCache::default())),
        );
        // 队列重新移交时清空旁路提示,包括复用同一 ContextID 的新 task。
        // 不包含任何 guest 架构状态,翻译块本身仍按进程共享。
        context_cache.clear();
        // 所有地址均在进程内消费,不进入 shared Context/Binder 数据。
        tlb.context_cache
            .store(context_cache.address().0, Ordering::Relaxed);
        let mut image = context.as_ref().unwrap().load_image();
        let mut contract = EntryContract::canonical(None);
        let mut checked_entry: Option<(Arc<Block>, u64)> = None;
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
            let block = match self.block(execution.as_ref().unwrap(), GuestPc(image.pc), contract) {
                Ok(block) => block,
                Err(FetchError::Changed) => {
                    execution.take();
                    self.refresh_sources()?;
                    contract = EntryContract::canonical(None);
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
                    // ESR: instruction abort, translation/permission/alignment fault.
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
            if block.emission.entry.id.0 == 0 {
                context_cache.prepare(
                    execution.as_ref().unwrap().generation(),
                    GuestPc(image.pc),
                    block.address(),
                );
            } else {
                // 非 canonical 块不能作为间接入口;仍须撤掉上代提示。
                context_cache.synchronize(execution.as_ref().unwrap().generation());
            }
            asm::prepare(tlb, &image, active, &block);
            if let Some((checked, generation)) = checked_entry.take() {
                if checked.id == block.id && generation == execution.as_ref().unwrap().generation() {
                    if let Some(offset) = block.emission.source_check_resume {
                        tlb.resume_native.store(block.address().0 + u64::from(offset), Ordering::Release);
                    }
                }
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
                self.refresh_sources().unwrap_or_else(|error| sys::fatal(error));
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
                context_cache.prepare(guard.generation(), GuestPc(image.pc), block.address());
                asm::prepare_same(tlb, image, active, &block);
                thread.running();
                execution = Some(guard);
                pending_image = None;
                #[cfg(feature = "probe")]
                self.syscall_resumes.fetch_add(1, Ordering::Relaxed);
                true
            };
            let boundary = asm::run_with_syscalls(tlb, &mut syscall_handoff);
            drop(syscall_handoff);
            if boundary == Boundary::Syscall {
                #[cfg(feature = "probe")]
                self.syscall_switches.fetch_add(1, Ordering::Relaxed);
                execution.take();
                let Some(active) = context.as_ref() else {
                    return Ok(());
                };
                image = pending_image.take().expect("已领取的 context 完整现场");
                context_cache =
                    Arc::clone(self.context_caches[active.id().0 as usize].get_or_init(|| {
                        Arc::new(crate::abi::context_cache::ContextCache::default())
                    }));
                context_cache.clear();
                tlb.context_cache
                    .store(context_cache.address().0, Ordering::Relaxed);
                contract = EntryContract::canonical(None);
                continue;
            }
            image = asm::image(tlb);
            let check_block = if boundary == Boundary::SourceCheck {
                execution.as_ref().and_then(|guard| guard.lookup(BlockKey::new(GuestPc(image.pc), crate::translate::ContractId(tlb.requested_contract.load(Ordering::Relaxed)))))
            } else { None };
            execution.take();
            let active = context.as_ref().expect("原生返回后仍拥有 context");
            contract = Self::contract_for(tlb.requested_contract.load(Ordering::Relaxed))?;
            match boundary {
                Boundary::SourceCheck => {
                    self.metrics.checks.fetch_add(1, Ordering::Relaxed);
                    #[cfg(feature = "probe")]
                    self.source_checks.fetch_add(1, Ordering::Relaxed);
                    self.refresh_sources()?;
                    if let Some(block) = check_block { checked_entry = Some((block, self.cache.generation())); }
                }
                Boundary::Dispatch | Boundary::Switch => {
                    self.metrics.dispatches.fetch_add(1, Ordering::Relaxed);
                }
                Boundary::Syscall => unreachable!("syscall 已在汇编直接交接"),
                Boundary::Fault => {
                    if tlb.code_write_fault.swap(0, Ordering::AcqRel) != 0 {
                        let (info, _) = asm::signal_state(tlb);
                        let address = u64::from_ne_bytes(info[16..24].try_into().expect("故障地址"));
                        self.allow_code_write(address)?;
                        contract = EntryContract::canonical(None);
                        continue;
                    }
                    if tlb.fault_signo.load(Ordering::Acquire) != 0 {
                        let (info, error) = asm::signal_state(tlb);
                        let signo = tlb.fault_signo.load(Ordering::Relaxed);
                        if signo != libc::SIGCHLD as u32 && self.reported_faults.fetch_add(1, Ordering::Relaxed) < 65_536 {
                            let words = self.memory.lock().expect("映射簿损坏").fetch(GuestPc(image.pc), 4);
                            log::error!("guest fault pc={:#x} sp={:#x} signo={} esr={:#x} address={:#x} source={:x?} regs={:x?}",
                                image.pc, image.sp, signo, error,
                                u64::from_ne_bytes(info[16..24].try_into().expect("故障地址")), words, image.regs);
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
                }
                Boundary::CacheInvalidate => {
                    let target = asm::cache_target(tlb);
                    self.mutate(target.0 & !4095, 4096, |_| 0);
                }
                Boundary::Stop => return Err(EngineError::Stopped),
            }
        }
    }

    /// 上游没有 MM 写入通知。交接边界先精确校验全部已发布快照,
    /// 再在执行闸写侧撤销变化页及其可执行别名/直连前驱。
    /// 交接路径与观察线程共用校验。观察线程提供外部改写的发现,
    /// 显式 IC 仍承担架构同步,不能把扫描周期当成同步指令的替代。
    fn refresh_sources(&self) -> Result<(), EngineError> {
        self.refresh_sources_batch(None)
    }
    fn refresh_sources_batch(&self, cursor: Option<&mut u64>) -> Result<(), EngineError> {
        let changed = self.metrics.scans.measure(|| {
            let execution = self.cache.execution();
            // 发布时已合并相同逻辑页的契约快照。周期轮转最多 128 页,
            // syscall/交接/ISB 仍逐字核对全部已发布代码,不缓存读取结果。
            let full = cursor.is_none();
            let (revision, pages) = execution.source_pages(cursor);
            let mut memory = self.memory.lock().expect("映射簿损坏");
            if memory.sources_need_protection() {
            for page in pages.iter() {
                memory.protect_code(page.pc.0, 4096, self.cache.protected())?;
            }
            if full { memory.sources_protected(); }
            }
            let mut changed = Vec::new();
            let mut input: Option<(u64, Vec<u32>)> = None;
            let mut strategies = std::collections::BTreeSet::new();
            for page in pages.iter() {
                if memory.has_dirty_code() || page.checked() { strategies.extend(page.strategies()); }
            }
            let pcs: Vec<_> = pages.iter().map(|page| page.pc).collect();
            if let Some(addresses) = memory.source_projection(&pcs, full.then_some(revision)) {
                self.metrics.native_scans.fetch_add(1, Ordering::Relaxed);
                self.metrics.source_pages.fetch_add(pages.len() as u64, Ordering::Relaxed);
                for (page, address) in pages.iter().zip(addresses) {
                    if page.changed_with(|offset, expected| sys::native_source_equal(
                        HostAddress(address.0 + offset as u64), expected)) { changed.push((page.pc.0, 4096)); }
                }
            } else {
            self.metrics.fallback_scans.fetch_add(1, Ordering::Relaxed);
            for page in pages.iter() {
                self.metrics.source_pages.fetch_add(1, Ordering::Relaxed);
                if input.as_ref().is_none_or(|(start, words)| page.pc.0 < *start
                    || page.pc.0 >= *start + words.len() as u64 * 4) {
                    input = match memory.fetch_contiguous(page.pc, 64 * 1024 / 4) {
                        Ok(words) => Some((page.pc.0, words)),
                        Err(FetchError::Io(error)) => return Err(EngineError::Io(error)),
                        _ => None,
                    };
                }
                let actual = input.as_ref().map(|(start, words)| {
                    let offset = ((page.pc.0 - *start) / 4) as usize;
                    &words[offset..(offset + 1024).min(words.len())]
                });
                if page.changed(actual) { changed.push((page.pc.0, 4096)); }
            }
            }
            for (pc, bytes, checked) in strategies {
                if memory.requires_source_check(pc, bytes) != checked {
                    changed.push((pc, bytes));
                }
            }
            Ok::<_, EngineError>(changed)
        })?;
        if changed.is_empty() { return Ok(()); }
        self.metrics.changed_ranges.fetch_add(changed.len() as u64, Ordering::Relaxed);
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        {
            let mutation = self.cache.mutation();
            let memory = self.memory.lock().expect("映射簿损坏");
            for (pc, bytes) in changed {
                // 原区间即使被解除映射也要撤销;当前仍存在的 backing
                // 别名由映射簿补全。不会原地修改已发布的分支。
                mutation.invalidate(GuestPc(pc), bytes);
                for (address, length) in memory.aliases(pc, bytes) {
                    mutation.invalidate(GuestPc(address), length);
                }
            }
        }
        self.unpause();
        Ok(())
    }

    fn block(
        &self,
        execution: &Execution<'_>,
        pc: GuestPc,
        entry: EntryContract,
    ) -> Result<Arc<Block>, FetchError> {
        self.metrics.lookups.fetch_add(1, Ordering::Relaxed);
        if let Some(block) = execution.lookup(BlockKey::new(pc, entry.id)) {
            let memory = self.memory.lock().expect("映射簿损坏");
            if memory.requires_source_check(pc.0, u64::from(block.emission.source_bytes)) != block.emission.source_check_resume.is_some() {
                return Err(FetchError::Changed);
            }
            self.metrics.lookup_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(block);
        }
        let mut words = self
            .memory
            .lock()
            .expect("映射簿损坏")
            .fetch(pc, MAX_BLOCK_WORDS)?;
        while let Some(required) = block::required_source_words(pc, &words)
            .filter(|required| *required > words.len() && *required <= MAX_REGION_WORDS)
        {
            let expanded = self.memory.lock().expect("映射簿损坏")
                .fetch(pc, required.max(words.len().saturating_mul(2)).min(MAX_REGION_WORDS))?;
            if expanded.len() <= words.len() { break; }
            words = expanded;
        }
        words.truncate(block::source_words(pc, &words));
        let geometry = Geometry::for_capacity(self.window.capacity).expect("已建立跳转表");
        loop {
            let check_source = self.memory.lock().expect("映射簿损坏").requires_source_check(pc.0, words.len() as u64 * 4);
            let source: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            let configuration = xxhash_rust::xxh3::xxh3_128(
                &[
                    self.config.hwcap1.to_le_bytes(),
                    self.config.hwcap2.to_le_bytes(),
                    self.window.capacity.to_le_bytes(),
                    u64::from(entry.id.0).to_le_bytes(),
                    u64::from(check_source).to_le_bytes(),
                ]
                .concat(),
            );
            let key = CacheKey::new(&source, Self::translator_hash(), configuration, pc);
            let page = self.memory.lock().expect("映射簿损坏").fetch(GuestPc(pc.0 & !4095), 1024)?;
            let page: Vec<u8> = page.iter().flat_map(|word| word.to_le_bytes()).collect();
            let key = DiskKey::new(key, &page);
            let cached = self.metrics.disk.measure(|| self.disk.load(key, pc)).unwrap_or_else(|error| {
                log::warn!("DBT 缓存读取失败: {error}");
                None
            });
            let emission = match cached {
                Some(emission) => {
                    self.metrics.disk_hits.fetch_add(1, Ordering::Relaxed);
                    emission
                }
                None => match self.metrics.translate.measure(|| if check_source { block::compile_checked(pc, &words, entry, geometry) } else { block::compile(pc, &words, entry, geometry) }) {
                    Ok(emission) => emission,
                    Err(CompileError::Registers) if words.len() > 1 => {
                        words.truncate(words.len() / 2);
                        continue;
                    }
                    Err(error) => {
                        log::error!("DBT compile failure pc={:#x} contract={} words={:x?}", pc.0, entry.id.0, words);
                        sys::fatal(error)
                    },
                },
            };
            {
                let mut memory = self.memory.lock().expect("映射簿损坏");
                memory.protect_code(pc.0, u64::from(emission.source_bytes), self.cache.protected())?;
                let current = memory.fetch(pc, emission.source_words.len())?;
                if current != emission.source_words { return Err(FetchError::Changed); }
                if memory.requires_source_check(pc.0, u64::from(emission.source_bytes)) != check_source {
                    // 首次 mprotect 可能失败并将页面转入严格校验路径。
                    // 此时还没有发布,重新选择对应配置的发射物即可。
                    continue;
                }
            }
            let block = match self.metrics.publish.measure(|| execution.publish(emission, self)) {
                Ok(block) => block,
                Err(crate::arena::lifecycle::CacheError::Changed) => return Err(FetchError::Changed),
                Err(error) => sys::fatal(error),
            };
            if let Some(sender) = &self.writer.lock().expect("缓存写队列损坏").sender {
                // 磁盘写入是可丢弃的优化,不阻塞执行线程。
                let _ = sender.try_send((key, Arc::clone(&block.emission)));
            }
            return Ok(block);
        }
    }

    fn mutate(&self, start: u64, length: u64, operation: impl FnOnce(&mut Memory) -> i64) -> i64 {
        let _serialized = self.mutation.lock().expect("失效编排锁损坏");
        self.pause();
        let mutation = self.cache.mutation();
        let mut memory = self.memory.lock().expect("映射簿损坏");
        for (address, bytes) in memory.aliases(start, length) {
            mutation.invalidate(GuestPc(address), bytes);
        }
        let result = match memory.clear_code_protection(start, length, self.cache.protected()) {
            Ok(()) => { memory.finish_code_write(start, length); operation(&mut memory) },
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
            memory.code_write_fault(address, self.cache.protected()).map(|aliases| {
                for (pc, bytes) in aliases { mutation.invalidate(GuestPc(pc), bytes); }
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
                    let projected = self.memory.lock().expect("映射簿损坏").projected_unmap_length(args[0], args[1]);
                    let result = self.mutate(args[0], projected, |memory| memory.unmap(args[0], args[1]));
                    // 产品回收可能由 AMS 直接终结进程,未必调用 stop。
                    // 在冷 unmap 边界保留累计快照,不依赖析构输出。
                    if self.metrics.lookups.load(Ordering::Relaxed) != 0 {
                        log::info!("DBT profile unmap start={:#x} bytes={} {}", args[0], args[1], self.metrics);
                    }
                    result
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
        {
            let _wait = self.source_wait.lock().expect("源码观察等待锁损坏");
            self.source_wake.notify_all();
        }
        sys::wake_peer_watch(&self.peer_wakeup);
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
        if let Some(join) = self.peer_join.lock().expect("死亡观察线程表损坏").take() {
            let _ = join.join();
        }
        if let Some(join) = self.source_join.lock().expect("源码观察线程表损坏").take() {
            let _ = join.join();
        }
        let mut writer = self.writer.lock().expect("缓存写队列损坏");
        writer.sender.take();
        let join = writer.join.take();
        drop(writer);
        if let Some(join) = join {
            let _ = join.join();
        }
        if let Some(control) = &self.control { control.stop(); }
        log::info!("DBT profile {}", self.metrics);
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

    fn translator_hash() -> u128 {
    static HASH: OnceLock<u128> = OnceLock::new();
    *HASH.get_or_init(|| {
        xxhash_rust::xxh3::xxh3_128(
            concat!(
                include_str!("../isa/mod.rs"),
                include_str!("../isa/rename.rs"),
                include_str!("../isa/encode.rs"),
                include_str!("../translate/mod.rs"),
                include_str!("../translate/block.rs"),
                include_str!("../translate/constants.rs"),
                include_str!("../abi/engine.rs"),
                include_str!("../abi/context_cache.rs"),
                include_str!("../abi/mod.rs"),
                include_str!("asm.rs"),
                include_str!("../../abi/gvisor/sysmsg_abi.h"),
                include_str!("../../abi/gvisor/context_queue.h"),
                include_str!("../../abi/gvisor/syscall_message.h"),
                include_str!("../../Cargo.lock")
            )
            .as_bytes(),
        )
    })
}

}
