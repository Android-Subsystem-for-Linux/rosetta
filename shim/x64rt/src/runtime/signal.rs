//! x64 signal action 安装、原生入口和信号帧生命周期。
mod frame;

use super::syscall::{Result, call, copy_from_user, copy_to_user, error_number};
use crate::abi::{
    X64_SIGNAL_COUNT, X64_SS_DISABLE, X64_SS_ONSTACK, X64SignalAction, X64SignalStack, X64rtControl,
};
use std::{collections::BTreeMap, sync::Mutex};
use zerocopy::{FromBytes, IntoBytes};

type SignalResult<T> = core::result::Result<T, i64>;

const DEFAULT_ACTION: X64SignalAction = X64SignalAction {
    handler: 0,
    flags: 0,
    restorer: 0,
    mask: 0,
};
static ACTIONS: Mutex<BTreeMap<u64, [X64SignalAction; X64_SIGNAL_COUNT]>> =
    Mutex::new(BTreeMap::new());

pub(super) fn initialize_dispositions() -> core::result::Result<(), String> {
    let mut actions = [DEFAULT_ACTION; X64_SIGNAL_COUNT];
    for signal in 1..=X64_SIGNAL_COUNT as i32 {
        if matches!(signal, 9 | 19) {
            continue;
        }
        if native_ignored(signal)
            .map_err(|error| format!("query native disposition for signal {signal}: {error}"))?
        {
            actions[(signal - 1) as usize].handler = 1;
        }
    }
    let mut registry = ACTIONS.lock().expect("x64 signal actions poisoned");
    registry.clear();
    registry.insert(super::current_pid(), actions);
    Ok(())
}

fn native_ignored(signal: i32) -> core::result::Result<bool, i64> {
    if matches!(signal, 32..=34) {
        let mut native = [0u64; 4];
        call(
            libc::SYS_rt_sigaction,
            [signal as u64, 0, &raw mut native as u64, 8, 0, 0],
        )?;
        return Ok(native[0] == 1);
    }
    // SAFETY: native 的有效 sigaction 存储允许零初始化；只作为 oldact 输出。
    let mut native: libc::sigaction = unsafe { core::mem::zeroed() };
    // SAFETY: act 为空只查询，不改变 disposition；native 可写且当前线程 errno 有效。
    let result = unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut native) };
    if result != 0 {
        // SAFETY: 刚失败的 sigaction 在当前线程设置了 errno。
        return Err(error_number(unsafe { *libc::__errno_location() }));
    }
    Ok(native.sa_sigaction == libc::SIG_IGN)
}

const RAX: usize = 0;
const RDI: usize = 7;
const RSI: usize = 6;
const RDX: usize = 2;
const RSP: usize = 4;
const ENTRY_FLAG_CLEAR: u64 = (1 << 8) | (1 << 10) | (1 << 16);

pub fn rt_sigprocmask(how: u64, set: u64, oldset: u64, sigsetsize: u64) -> Result {
    if sigsetsize != 8 {
        return Err(error_number(libc::EINVAL));
    }
    let mut mask = 0u64;
    if set != 0 {
        let mut bytes = [0; 8];
        copy_from_user(set, &mut bytes)?;
        mask = u64::from_ne_bytes(bytes);
    }
    let mut previous = 0u64;
    call(
        libc::SYS_rt_sigprocmask,
        [
            how,
            if set == 0 { 0 } else { &raw const mask as u64 },
            if oldset == 0 {
                0
            } else {
                &raw mut previous as u64
            },
            8,
            0,
            0,
        ],
    )?;
    if oldset != 0 {
        copy_to_user(oldset, &previous.to_ne_bytes())?;
    }
    Ok(0)
}

pub fn rt_sigpending(address: u64) -> Result {
    let mut pending = 0u64;
    call(
        libc::SYS_rt_sigpending,
        [&raw mut pending as u64, 8, 0, 0, 0, 0],
    )?;
    copy_to_user(address, &pending.to_ne_bytes())?;
    Ok(0)
}

pub fn rt_sigsuspend(control: &mut X64rtControl, set: u64, sigsetsize: u64) -> Result {
    if sigsetsize != 8 {
        return Err(error_number(libc::EINVAL));
    }
    let mut bytes = [0; 8];
    copy_from_user(set, &mut bytes)?;
    let mask = u64::from_ne_bytes(bytes);
    // 原生 handler 可以直接进入 x64；即使不再返回本 syscall，也必须得到 EINTR。
    control.x64.gpr[RAX] = (-i64::from(libc::EINTR)) as u64;
    call(
        libc::SYS_rt_sigsuspend,
        [&raw const mask as u64, 8, 0, 0, 0, 0],
    )
}

pub fn rt_sigaction(signal: u64, act: u64, oldact: u64, sigsetsize: u64) -> Result {
    if sigsetsize != 8 || signal == 0 || signal > 64 || matches!(signal, 9 | 19) {
        return Err(error_number(libc::EINVAL));
    }
    let previous = current_action(signal as i32);
    if act != 0 {
        let action = read_action(act)?;
        install_native(signal as i32, &action)?;
        update_action(signal as i32, action);
    }
    if oldact != 0 {
        copy_to_user(oldact, previous.as_bytes())?;
    }
    Ok(0)
}

pub fn rt_sigaltstack(control: &mut X64rtControl, ss: u64, oldss: u64) -> Result {
    if oldss != 0 {
        let mut current = control.signal_stack;
        if current.contains(control.x64.gpr[RSP]) {
            current.flags |= X64_SS_ONSTACK;
        }
        copy_to_user(oldss, current.as_bytes())?;
    }
    if ss != 0 {
        let mut bytes = [0; 24];
        copy_from_user(ss, &mut bytes)?;
        let next =
            X64SignalStack::read_from_bytes(&bytes).map_err(|_| error_number(libc::EFAULT))?;
        update_altstack(control, next)?;
    }
    Ok(0)
}

pub fn rt_sigreturn(control: &mut X64rtControl) -> SignalResult<()> {
    let (context, fpstate) = frame::read(control)?;
    set_native_mask(frame::mask(&context))?;
    frame::restore(control, &context, fpstate.as_ref());
    update_altstack(control, frame::stack(&context))?;
    control.fault.pending = 0;
    Ok(())
}

pub fn force_sigsegv(error: i64) -> ! {
    update_action(libc::SIGSEGV, X64SignalAction::default());
    if let Err(native_error) = install_native(libc::SIGSEGV, &X64SignalAction::default()) {
        eprintln!(
            "x64rt: install forced SIGSEGV failed after rt_sigreturn error {error}: {native_error}"
        );
        std::process::exit(127);
    }
    let mask = 1u64 << (libc::SIGSEGV - 1);
    if let Err(native_error) = call(
        libc::SYS_rt_sigprocmask,
        [libc::SIG_UNBLOCK as u64, &raw const mask as u64, 0, 8, 0, 0],
    ) {
        eprintln!(
            "x64rt: unblock forced SIGSEGV failed after rt_sigreturn error {error}: {native_error}"
        );
        std::process::exit(127);
    }
    let result = call(
        libc::SYS_tgkill,
        [
            u64::from(std::process::id()),
            super::current_tid(),
            libc::SIGSEGV as u64,
            0,
            0,
            0,
        ],
    );
    eprintln!("x64rt: forced SIGSEGV after rt_sigreturn error {error} returned {result:x?}");
    std::process::exit(127)
}

fn read_action(address: u64) -> core::result::Result<X64SignalAction, i64> {
    let mut bytes = [0; 32];
    copy_from_user(address, &mut bytes)?;
    X64SignalAction::read_from_bytes(&bytes).map_err(|_| error_number(libc::EFAULT))
}

fn current_action(signal: i32) -> X64SignalAction {
    let pid = super::current_pid();
    *ACTIONS
        .lock()
        .expect("x64 signal actions poisoned")
        .get(&pid)
        .unwrap_or_else(|| panic!("x64 signal actions are not registered for pid {pid}"))
        .get((signal - 1) as usize)
        .expect("validated signal action index")
}

fn update_action(signal: i32, action: X64SignalAction) {
    let pid = super::current_pid();
    ACTIONS
        .lock()
        .expect("x64 signal actions poisoned")
        .get_mut(&pid)
        .unwrap_or_else(|| panic!("x64 signal actions are not registered for pid {pid}"))
        [(signal - 1) as usize] = action;
}

pub(super) fn clone_dispositions(source: u64, clear: bool) -> core::result::Result<(), String> {
    let pid = super::current_pid();
    let mut registry = ACTIONS.lock().expect("x64 signal actions poisoned");
    let mut actions = registry
        .get(&source)
        .copied()
        .ok_or_else(|| format!("no signal actions for source pid {source}, child pid {pid}"))?;
    if clear {
        for action in &mut actions {
            if action.handler > 1 {
                *action = DEFAULT_ACTION;
            }
        }
    }
    registry.insert(pid, actions);
    Ok(())
}

pub(super) fn remove_dispositions() {
    ACTIONS
        .lock()
        .expect("x64 signal actions poisoned")
        .remove(&super::current_pid());
}

fn install_native(signal: i32, action: &X64SignalAction) -> Result {
    let flags = if action.handler > 1 {
        libc::SA_SIGINFO
            | (action.flags as i32
                & (libc::SA_RESTART | libc::SA_NODEFER | libc::SA_ONSTACK | libc::SA_RESETHAND))
    } else {
        0
    };
    let handler = if action.handler > 1 {
        super::gate::signal_gate as *const () as usize
    } else {
        action.handler as usize
    };
    if matches!(signal, 32..=34) {
        // musl 的公开 sigaction 拒绝其保留的32–34号信号；A64 kernel action 与 x64
        // 一样由 handler/flags/restorer/8字节mask组成。原生 gate 不返回，无需 restorer。
        let native = [handler as u64, flags as u64, 0, action.mask];
        call(
            libc::SYS_rt_sigaction,
            [signal as u64, &raw const native as u64, 0, 8, 0, 0],
        )?;
        return Ok(0);
    }
    let mut native: libc::sigaction = unsafe { core::mem::zeroed() };
    native.sa_flags = flags;
    native.sa_sigaction = handler;
    native.sa_mask = native_mask(action.mask);
    // SAFETY: native 是按 A64 libc ABI 初始化的完整 sigaction；只读取当前线程 errno。
    let result = unsafe { libc::sigaction(signal, &native, std::ptr::null_mut()) };
    if result != 0 {
        // SAFETY: 刚失败的 sigaction 在当前线程设置了 errno。
        return Err(error_number(unsafe { *libc::__errno_location() }));
    }
    Ok(0)
}

pub fn deliver_fault(control: &mut X64rtControl, oldmask: u64) -> core::result::Result<(), i64> {
    let signal = i32::from_ne_bytes(control.fault.info[..4].try_into().unwrap());
    if !(1..=64).contains(&signal) {
        return Err(error_number(libc::EINVAL));
    }
    let action = current_action(signal);
    if action.handler <= 1 {
        control.fault.pending = 0;
        return Ok(());
    }
    let (stack, info, context) = frame::write(control, &action, oldmask)?;
    control.x64.gpr[RAX] = 0;
    control.x64.gpr[RDI] = signal as u64;
    control.x64.gpr[RSI] = info;
    control.x64.gpr[RDX] = context;
    control.x64.gpr[RSP] = stack;
    control.x64.pc = action.handler;
    control.x64.flags &= !ENTRY_FLAG_CLEAR;
    control.x64.deferred = [0; 4];
    frame::reset_fp(&mut control.x64);
    if action.flags & libc::SA_RESETHAND as u64 != 0 {
        update_action(signal, X64SignalAction::default());
    }
    control.fault.pending = 0;
    Ok(())
}

fn update_altstack(control: &mut X64rtControl, mut next: X64SignalStack) -> SignalResult<()> {
    if control.signal_stack.contains(control.x64.gpr[RSP]) {
        return Err(error_number(libc::EPERM));
    }
    if next.flags & X64_SS_DISABLE != 0 {
        control.signal_stack = X64SignalStack::default();
    } else {
        if next.size < 2048 {
            return Err(error_number(libc::ENOMEM));
        }
        next.flags &= X64_SS_DISABLE;
        control.signal_stack = next;
    }
    Ok(())
}

fn set_native_mask(value: u64) -> SignalResult<()> {
    call(
        libc::SYS_rt_sigprocmask,
        [
            libc::SIG_SETMASK as u64,
            &raw const value as u64,
            0,
            8,
            0,
            0,
        ],
    )?;
    Ok(())
}

fn native_mask(value: u64) -> libc::sigset_t {
    let mut mask: libc::sigset_t = unsafe { core::mem::zeroed() };
    let bytes = value.to_ne_bytes();
    // SAFETY: mask 的存储容量不小于8字节，源数组在调用期间有效。
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), &raw mut mask as *mut u8, bytes.len());
    }
    mask
}
