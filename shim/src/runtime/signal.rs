//! 执行线程登记与进程信号处置。信号侧只读稳定节点和不可变产物，不分配、不等锁。
mod dispatch;
mod forwarding;
mod info;
mod stack;

pub use info::{Fault, SignalInfo};

use super::{Executable, asm};
use crate::state::Frame;
use std::{
    cell::UnsafeCell,
    io,
    marker::PhantomData,
    ptr::NonNull,
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};

struct Slot {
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
    #[error("不支持的同步 siginfo: signal={signal}, code={code}")]
    SignalInfo { signal: i32, code: i32 },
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

/// 绑定当前原生线程；guest Frame 可以在不同执行线程之间交接。
pub struct Registration {
    // 清 TLS 失败时必须留下这一个 inactive 节点；不能让 key 指向已释放内存。
    slot: NonNull<Slot>,
    key: libc::pthread_key_t,
    _stack: stack::Stack,
    _owner: PhantomData<Rc<()>>,
}

impl Registration {
    pub fn new() -> io::Result<Self> {
        let key = match *OWNER.get_or_init(|| {
            let mut key = 0;
            let error = unsafe { libc::pthread_key_create(&mut key, None) };
            if error == 0 { Ok(key) } else { Err(error) }
        }) {
            Ok(key) => key,
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        };
        if !unsafe { libc::pthread_getspecific(key) }.is_null() {
            return Err(io::Error::other("execution thread already registered"));
        }
        let stack = stack::Stack::install()?;
        match *INSTALLED.get_or_init(Self::install) {
            Ok(()) => {}
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        }
        // handler 只读本线程 TLS，没有跨线程读者或回收期，不需要永久链表。
        // 裸指针发布前即交出 Box 的活期借用；整个 TLS 活期不再经过 Box
        // Deref/可变借用，detach 成功后才还原 Box 并释放。
        let slot = Box::into_raw(Box::new(Slot {
            active: AtomicPtr::new(std::ptr::null_mut()),
        }));
        let error = unsafe { libc::pthread_setspecific(key, slot.cast()) };
        if error != 0 {
            unsafe { drop(Box::from_raw(slot)) };
            return Err(io::Error::from_raw_os_error(error));
        }
        Ok(Self {
            slot: NonNull::new(slot).expect("Box allocation is non-null"),
            key,
            _stack: stack,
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
        unsafe { self.slot.as_ref() }
            .active
            .store((&active as *const Active).cast_mut(), Ordering::Release);
        let target = executable.artifact.target();
        let dit = frame.isa() == crate::source::Isa::A64 && target.guest_a64().dit();
        let pstate = unsafe { asm::enter(active.frame, address, dit) };
        unsafe { self.slot.as_ref() }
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
            // SA_ONSTACK 也影响未登记的 ART/宿主线程，必须保留原选择。
            // 当前生成码始终使用有效 host SP，不能为未来 native-SP 候选
            // 提前改变全进程的旧 handler 栈语义。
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
        unsafe { self.slot.as_ref() }
            .active
            .store(std::ptr::null_mut(), Ordering::Release);
        // 同线程信号要先返回，Drop 才能继续；TLS 清成功后 handler 不再
        // 能取得节点。不存在跨线程扫描者，因此立即释放即可。
        if unsafe { libc::pthread_setspecific(self.key, std::ptr::null()) } == 0 {
            unsafe { drop(Box::from_raw(self.slot.as_ptr())) };
        } else {
            log::error!("failed to clear signal TLS; retaining inactive registration node");
        }
    }
}
