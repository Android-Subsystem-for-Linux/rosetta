//! 执行线程登记与进程信号处置。信号侧只读稳定节点和不可变产物，不分配、不等锁。
mod dispatch;
mod forwarding;

use super::{Executable, asm};
use crate::state::Frame;
use std::{
    cell::UnsafeCell,
    io,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub signal: i32,
    pub code: i32,
    pub address: u64,
    /// 软件复刻的 guest 异常没有内核故障 PC，不能伪造一个地址。
    pub native_pc: Option<u64>,
    /// 原生信号帧实际携带的 A64 ESR；软件异常或缺席记录为 None。
    pub syndrome: Option<u64>,
}

struct Slot {
    next: *mut Slot,
    claimed: AtomicBool,
    active: AtomicPtr<Active>,
}

struct Active {
    executable: *const Executable,
    frame: *mut Frame,
    fault: UnsafeCell<Option<Fault>>,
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
}

struct Previous {
    action: libc::sigaction,
    reset: AtomicBool,
}

const SIGNALS: [i32; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
];
static OLD: [AtomicPtr<Previous>; 5] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 5];
static INSTALLED: OnceLock<Result<(), i32>> = OnceLock::new();
// handler 只 get，不初始化。进程级 handler 存活期间不能删除或复用 key。
static OWNER: OnceLock<Result<libc::pthread_key_t, i32>> = OnceLock::new();
static HEAD: AtomicPtr<Slot> = AtomicPtr::new(std::ptr::null_mut());
static REGISTRATION: Mutex<()> = Mutex::new(());

/// 绑定当前原生线程；guest Frame 可以在不同执行线程之间交接。
pub struct Registration {
    slot: &'static Slot,
    key: libc::pthread_key_t,
    _owner: PhantomData<Rc<()>>,
}

impl Registration {
    #[cfg(test)]
    pub(super) fn slot_count() -> usize {
        let mut count = 0;
        let mut node = HEAD.load(Ordering::Acquire);
        while let Some(slot) = unsafe { node.as_ref() } {
            count += 1;
            node = slot.next;
        }
        count
    }
    pub fn new() -> io::Result<Self> {
        let key = match *OWNER.get_or_init(|| {
            let mut key = 0;
            let error = unsafe { libc::pthread_key_create(&mut key, None) };
            if error == 0 { Ok(key) } else { Err(error) }
        }) {
            Ok(key) => key,
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        };
        match *INSTALLED.get_or_init(Self::install) {
            Ok(()) => {}
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        }
        if !unsafe { libc::pthread_getspecific(key) }.is_null() {
            return Err(io::Error::other("execution thread already registered"));
        }
        let _guard = REGISTRATION
            .lock()
            .map_err(|_| io::Error::other("signal registry lock poisoned"))?;
        let mut node = HEAD.load(Ordering::Acquire);
        while let Some(slot) = unsafe { node.as_ref() } {
            if slot
                .claimed
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Self::bind(slot, key);
            }
            node = slot.next;
        }
        // 节点地址在信号读者存活时不失效；空节点复用，空间只随并发执行
        // 线程的高水位增长，不为历次线程创建持续分配，也没有固定数量上限。
        let slot = Box::leak(Box::new(Slot {
            next: HEAD.load(Ordering::Acquire),
            claimed: AtomicBool::new(true),
            active: AtomicPtr::new(std::ptr::null_mut()),
        }));
        HEAD.store(slot, Ordering::Release);
        Self::bind(slot, key)
    }

    fn bind(slot: &'static Slot, key: libc::pthread_key_t) -> io::Result<Self> {
        let error = unsafe { libc::pthread_setspecific(key, (slot as *const Slot).cast()) };
        if error != 0 {
            slot.claimed.store(false, Ordering::Release);
            return Err(io::Error::from_raw_os_error(error));
        }
        Ok(Self {
            slot,
            key,
            _owner: PhantomData,
        })
    }

    #[inline]
    pub(super) unsafe fn execute(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        address: u64,
    ) -> io::Result<Option<Fault>> {
        let active = Active {
            executable,
            frame,
            fault: UnsafeCell::new(None),
            failed: UnsafeCell::new(None),
        };
        self.slot
            .active
            .store((&active as *const Active).cast_mut(), Ordering::Release);
        let target = executable.artifact.target();
        let dit = frame.isa() == crate::source::Isa::A64 && target.guest_a64().dit();
        let pstate = unsafe { asm::enter(active.frame, address, dit) };
        self.slot
            .active
            .store(std::ptr::null_mut(), Ordering::Release);
        if let Some(error) = unsafe { *active.failed.get() } {
            return Err(io::Error::other(error));
        }
        let fault = unsafe { *active.fault.get() };
        if fault.is_none() && frame.isa() == crate::source::Isa::A64 {
            frame.merge_a64_pstate(pstate, target.a64_pstate_mask());
        }
        Ok(fault)
    }

    fn install() -> Result<(), i32> {
        for (index, signal) in SIGNALS.into_iter().enumerate() {
            let mut old: libc::sigaction = unsafe { core::mem::zeroed() };
            if unsafe { libc::sigaction(signal, std::ptr::null(), &mut old) } != 0 {
                return Self::rollback(index);
            }
            let mut action = old;
            action.sa_sigaction = Self::handle as *const () as usize;
            action.sa_flags = (action.sa_flags & !libc::SA_RESETHAND) | libc::SA_SIGINFO;
            OLD[index].store(
                Box::into_raw(Box::new(Previous {
                    action: old,
                    reset: AtomicBool::new(false),
                })),
                Ordering::Release,
            );
            if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
                return Self::rollback(index);
            }
        }
        Ok(())
    }

    fn rollback(installed: usize) -> Result<(), i32> {
        let error = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        for (index, signal) in SIGNALS.into_iter().enumerate().take(installed) {
            if let Some(old) = unsafe { OLD[index].load(Ordering::Acquire).as_ref() } {
                unsafe {
                    libc::sigaction(signal, &old.action, std::ptr::null_mut());
                }
            }
        }
        Err(error)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.slot
            .active
            .store(std::ptr::null_mut(), Ordering::Release);
        // key 在进程期内始终有效。清 TLS 失败时不能复用该槽，否则当前
        // 线程的旧指针可能访问另一线程的新 Active。
        if unsafe { libc::pthread_setspecific(self.key, std::ptr::null()) } == 0 {
            self.slot.claimed.store(false, Ordering::Release);
        }
    }
}
