//! 执行线程登记与进程信号处置。信号侧只读稳定节点和不可变产物，不分配、不等锁。
mod control;
mod dispatch;
mod forwarding;
mod info;
mod install;
pub(in crate::runtime) mod mask;
pub(in crate::runtime) mod pipe;
mod recovery;
mod run;
mod stack;
pub(in crate::runtime) mod wake;

pub use info::{Fault, SignalInfo};

use super::{Executable, asm};
use crate::{source::Isa, state::Frame};
use std::{
    cell::{Cell, UnsafeCell},
    io,
    marker::PhantomData,
    ops::Range,
    ptr::NonNull,
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum SoftMmuTrapKind {
    SlowRead,
    SlowWrite,
    OobRead,
    OobWrite,
    CacheRead,
    CacheWrite,
}

impl SoftMmuTrapKind {
    #[inline]
    pub(in crate::runtime) fn is_write(self) -> bool {
        matches!(self, Self::SlowWrite | Self::OobWrite | Self::CacheWrite)
    }

    #[inline]
    pub(in crate::runtime) fn is_cache(self) -> bool {
        matches!(self, Self::CacheRead | Self::CacheWrite)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) struct TsoUnalignedBlock {
    pub block_id: u64,
    pub block_entry: u64,
    pub block_isa: Isa,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum NativeOutcome {
    Stop(super::Stop),
    /// Arena 产物内的同步故障，附带精确产物归属以支持 16 KiB 宿主跨链去优化。
    NativeFault {
        fault: Fault,
        block_id: u64,
        block_entry: u64,
        block_isa: Isa,
        has_a64_exclusive: bool,
        has_soft_mmu: bool,
    },
    SoftMmuTrap {
        kind: SoftMmuTrapKind,
        guest_ea: u64,
    },
    /// x64/x86 强序访存（`LDAPR`/`LDAPUR`/`STLR`/`STLUR`/LRCPC3 SIMD）触发 `SIGBUS/BUS_ADRALN`：
    /// 记录故障 guest PC 并降级为 Half-Barrier 后重编重试。
    TsoUnaligned {
        block: Option<TsoUnalignedBlock>,
    },
    AliasRetry,
    AliasBusRetry,
}

impl NativeOutcome {
    pub(in crate::runtime) fn into_stop(self) -> Option<super::Stop> {
        match self {
            Self::Stop(stop) => Some(stop),
            Self::NativeFault { fault, .. } => Some(super::Stop::Fault(fault)),
            Self::TsoUnaligned { .. } => Some(super::Stop::TsoUnaligned),
            Self::SoftMmuTrap { .. } | Self::AliasRetry | Self::AliasBusRetry => None,
        }
    }
}

pub(in crate::runtime) enum ActiveOwner {
    Arena(*const super::arena::Mapping),
    Single(*const super::scratch::ScratchExecutable),
}

#[derive(Clone, Copy)]
enum PendingExecutable {
    Arena(*const Executable),
    Single(*const super::scratch::ScratchExecutable),
}

impl PendingExecutable {
    #[inline]
    fn is_single_step(self) -> bool {
        matches!(self, Self::Single(_))
    }
}

struct Slot {
    active: AtomicPtr<Active>,
    live: AtomicBool,
    receiver: UnsafeCell<Option<pipe::ThreadReceiver>>,
    local: UnsafeCell<Option<pipe::ThreadReceiver>>,
    atomic_receiver: UnsafeCell<Option<pipe::ThreadReceiver>>,
    pending: AtomicU32,
    error: AtomicI32,
}

struct PendingRecovery {
    executable: PendingExecutable,
    offset: u32,
    native: crate::recovery::NativeState,
    kind: RecoveryKind,
}

enum RecoveryKind {
    Interrupt,
    Fault {
        signal: i32,
        code: i32,
        captured: SignalInfo,
        native_address: u64,
    },
}

struct Active {
    /// 本次调用的代码区或线程私有单步暂存页；handler 按实际 PC 找回所在产物，生成码跨产物
    /// 衔接时不记录当前产物。
    owner: ActiveOwner,
    /// 16 KiB 子页模式下的别名池地址区间，用于识别别名槽竞态 `SIGSEGV` 与文件截断 `SIGBUS`。
    alias_pool: Option<Range<u64>>,
    /// 本次调用经 DIT 入场；同一 Code 的产物共用 Target。
    dit: bool,
    frame: *mut Frame,
    /// 信号处理器只把寄存器现场与产物指针写进本栈槽，离开信号上下文后在普通栈解码恢复。
    pending: UnsafeCell<Option<PendingRecovery>>,
    failed: UnsafeCell<Option<SignalFailure>>,
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
enum SignalFailure {
    #[error(transparent)]
    Context(#[from] super::context::ContextError),
    #[error(transparent)]
    Recovery(#[from] crate::recovery::RecoveryError),
    #[error("内部状态访问产生原生故障: signal={signal}, pc={pc:#x}")]
    Internal { signal: i32, pc: u64 },
    #[error("不支持的同步 siginfo: signal={signal}, code={code}")]
    SignalInfo { signal: i32, code: i32 },
}

struct Previous {
    action: libc::sigaction,
    reset: AtomicBool,
}

const SIGNALS: [i32; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
    libc::SIGCHLD,
];
static OLD: [AtomicPtr<Previous>; 6] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 6];
static INSTALLED: OnceLock<Result<(), i32>> = OnceLock::new();
// handler 只 get，不初始化。进程级 handler 存活期间不能删除或复用 key。
static OWNER: OnceLock<Result<libc::pthread_key_t, i32>> = OnceLock::new();

thread_local! {
    // 仅由已完成 BirthMask::execution() 的专用执行线程置位；Mask::block() 期间暂清，
    // 仅在放行同步信号恢复成功后还原。其余线程始终保持 false 并走内核 pthread_sigmask。
    static MANAGED_EXECUTION_MASK: Cell<bool> = const { Cell::new(false) };
}

/// 当前线程在本调用期间是否已确认具备同步信号 fixup 条件。
#[derive(Clone, Copy)]
pub(in crate::runtime) struct SourceFixup(bool);

impl SourceFixup {
    #[inline]
    pub(in crate::runtime) fn available(self) -> bool {
        self.0
    }
}

/// 绑定当前原生线程；guest Frame 可以在不同执行线程之间交接。
pub struct Registration {
    // 清 TLS 失败时必须留下这一个 inactive 节点；不能让 key 指向已释放内存。
    slot: NonNull<Slot>,
    key: libc::pthread_key_t,
    _stack: stack::Stack,
    previous_blocked: Option<bool>,
    atomic: super::atomic_sync::AtomicSlot,
    /// 本线程的出口查找缓存，经 Frame.lookup 交给生成码。
    lookup: std::sync::Arc<super::native::LookupCache>,
    /// 仅在普通 Rust 栈使用的冷恢复解码 LRU，避免重复故障/抢占反复解码同一块。
    recovery_cache: recovery::RecoveryCache,
    _owner: PhantomData<Rc<()>>,
}

impl Registration {
    fn slot(&self) -> &Slot {
        // SAFETY: Registration独占当前线程的节点；只有清除TLS成功后才在Drop中释放。
        unsafe { self.slot.as_ref() }
    }

    pub fn new() -> io::Result<Self> {
        let key = match *OWNER.get_or_init(|| {
            let mut key = 0;
            // SAFETY: key指向本栈帧的输出槽；成功创建的进程级key不再删除。
            let error = unsafe { libc::pthread_key_create(&mut key, None) };
            if error == 0 { Ok(key) } else { Err(error) }
        }) {
            Ok(key) => key,
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        };
        // SAFETY: key已成功创建；这里只查询当前线程是否已有登记。
        if !unsafe { libc::pthread_getspecific(key) }.is_null() {
            return Err(io::Error::other("execution thread already registered"));
        }
        let stack = stack::Stack::install()?;
        match *INSTALLED.get_or_init(Self::install) {
            Ok(()) => {}
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        }
        let atomic = super::atomic_sync::AtomicSlot::acquire()?;
        let lookup = super::native::LookupCache::register()?;
        // 没有跳转表的入场使用共享的空缓存；在这里建立，入场路径只读已初始化的值。
        super::native::LookupCache::empty();
        // handler 只读本线程 TLS，没有跨线程读者或回收期，不需要永久链表。
        // 裸指针发布前即交出 Box 的活期借用；整个 TLS 活期不再经过 Box
        // Deref/可变借用，detach 成功后才还原 Box 并释放。
        let slot = Box::into_raw(Box::new(Slot {
            active: AtomicPtr::new(std::ptr::null_mut()),
            live: AtomicBool::new(true),
            receiver: UnsafeCell::new(None),
            local: UnsafeCell::new(None),
            atomic_receiver: UnsafeCell::new(None),
            pending: AtomicU32::new(0),
            error: AtomicI32::new(0),
        }));
        // SAFETY: 节点已由Box转交稳定地址，成功后保持到TLS解除之前。
        let error = unsafe { libc::pthread_setspecific(key, slot.cast()) };
        if error != 0 {
            // SAFETY: setspecific失败未发布节点，Box所有权仍由本构造过程持有。
            unsafe { drop(Box::from_raw(slot)) };
            return Err(io::Error::from_raw_os_error(error));
        }
        Ok(Self {
            slot: NonNull::new(slot).expect("Box allocation is non-null"),
            key,
            _stack: stack,
            previous_blocked: None,
            atomic,
            lookup,
            recovery_cache: recovery::RecoveryCache::default(),
            _owner: PhantomData,
        })
    }

    pub(in crate::runtime) fn clear_recovery_cache(&mut self) {
        self.recovery_cache.clear();
    }

    #[inline]
    pub(in crate::runtime) fn set_managed_execution_mask(managed: bool) {
        MANAGED_EXECUTION_MASK.with(|flag| flag.set(managed));
    }

    #[inline]
    pub(super) fn swap_managed_execution_mask(managed: bool) -> bool {
        MANAGED_EXECUTION_MASK.with(|flag| flag.replace(managed))
    }

    #[inline]
    pub(in crate::runtime) fn source_fixup() -> SourceFixup {
        SourceFixup(Self::has_source_fixup())
    }

    /// 当前线程是否处于活跃的执行端信号处置期（已安装进程级 SIGSEGV/SIGBUS fixup
    /// 处理器、本线程 sigaltstack 仍在役，且当前线程信号掩码放行了同步 SIGSEGV/SIGBUS）。
    /// 未登记线程、退役残留 TLS 槽位或屏蔽了同步故障信号的上下文返回 false，回退内核安全读取。
    #[inline]
    pub(in crate::runtime) fn has_source_fixup() -> bool {
        // SAFETY: current() 只读当前线程 TLS；节点在 detach 前保持有效，退役后 live 已置 false。
        let Some(slot) = (unsafe { Self::current().as_ref() }) else {
            return false;
        };
        if !slot.live.load(Ordering::Acquire) {
            return false;
        }
        if MANAGED_EXECUTION_MASK.with(Cell::get) {
            return true;
        }
        // SAFETY: sigset_t 为纯位图，零初始化合法；set 为空指针时 pthread_sigmask 仅查询当前掩码。
        unsafe {
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) == 0
                && libc::sigismember(&mask, libc::SIGSEGV) == 0
                && libc::sigismember(&mask, libc::SIGBUS) == 0
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.slot().live.store(false, Ordering::Release);
        self.slot()
            .active
            .store(std::ptr::null_mut(), Ordering::Release);
        let quiesced = if self.slot().has_atomic_receiver() {
            let result = (|| {
                let guard = mask::Mask::block()?;
                let slot = self.slot();
                for receiver in slot.receivers().into_iter().flatten() {
                    receiver.disarm()?;
                }
                // fasync_remove_entry与kill_fasync使用同一fa_lock；disarm后不会再
                // 生成本实例的通知。仍保留Slot和FD，让已排队的线程通知先交付。
                mask::Mask::set(false)?;
                Ok::<_, io::Error>(guard)
            })();
            match result {
                Ok(guard) => Some(guard),
                Err(error) => {
                    log::error!(
                        "failed to quiesce atomic control sources; retaining inactive signal TLS: {error}"
                    );
                    return;
                }
            }
        } else {
            // SAFETY: Drop尚未释放Slot，当前线程只读已经发布的接收端。
            if unsafe { &*self.slot.as_ref().local.get() }.is_some()
                && let Err(error) = mask::Mask::set(true)
            {
                log::error!(
                    "failed to block local wake during retirement; retaining inactive signal TLS: {error}"
                );
                return;
            }
            None
        };
        // 同线程信号要先返回，Drop 才能继续；TLS 清成功后 handler 不再
        // 能取得节点。不存在跨线程扫描者，因此立即释放即可。
        // SAFETY: key属于本Registration，撤下指针后新handler不能取得该节点。
        if unsafe { libc::pthread_setspecific(self.key, std::ptr::null()) } == 0 {
            // SAFETY: 构造时转出的唯一Box所有权已从TLS收回，没有活跃调用或借用。
            unsafe { drop(Box::from_raw(self.slot.as_ptr())) };
        } else {
            log::error!("failed to clear signal TLS; retaining inactive registration node");
        }
        drop(quiesced);
        if let Some(blocked) = self.previous_blocked
            && let Err(error) = mask::Mask::set(blocked)
        {
            log::error!("failed to restore control signal mask: {error}");
        }
    }
}
