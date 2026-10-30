//! x64 线程的独立 A64 栈/TLS、启动同步与 CHILD_CLEARTID 生命周期。
use super::syscall::{
    MAX_X64_USER_ADDRESS, Result, call, copy_from_user, copy_to_user, error_number,
};
use crate::abi::{X64RT_RAX, X64RT_RSP, X64State, X64rtControl};
use std::{
    cell::Cell,
    mem::MaybeUninit,
    sync::mpsc::{Sender, channel},
};
use zerocopy::FromBytes;

const X64_CLONE_VM: u64 = 0x0000_0100;
const X64_CLONE_VFORK: u64 = 0x0000_4000;
const X64_CLONE_FS: u64 = 0x0000_0200;
const X64_CLONE_FILES: u64 = 0x0000_0400;
const X64_CLONE_SIGHAND: u64 = 0x0000_0800;
const X64_CLONE_THREAD: u64 = 0x0001_0000;
const X64_CLONE_SYSVSEM: u64 = 0x0004_0000;
const X64_CLONE_SETTLS: u64 = 0x0008_0000;
const X64_CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const X64_CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const X64_CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const X64_CLONE_CLEAR_SIGHAND: u64 = 0x1_0000_0000;
const SHARED_THREAD: u64 = X64_CLONE_VM
    | X64_CLONE_FS
    | X64_CLONE_FILES
    | X64_CLONE_SIGHAND
    | X64_CLONE_THREAD
    | X64_CLONE_SYSVSEM;
const SUPPORTED_THREAD: u64 = SHARED_THREAD
    | X64_CLONE_SETTLS
    | X64_CLONE_PARENT_SETTID
    | X64_CLONE_CHILD_CLEARTID
    | X64_CLONE_CHILD_SETTID;
const FS: usize = 2;
const FUTEX_WAKE: u64 = 1;
const RUNTIME_STACK_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy)]
struct CurrentThread {
    managed: bool,
    clear_tid: u64,
}

thread_local! {
    static CURRENT: Cell<CurrentThread> = const {
        Cell::new(CurrentThread {
            managed: false,
            clear_tid: 0,
        })
    };
}

#[derive(Clone, Copy, Default)]
struct ProcessStart {
    stack: Option<u64>,
    tls: Option<u64>,
    actions_from: u64,
    clear_sighand: bool,
}

struct ThreadStart {
    state: X64State,
    flags: u64,
    child_stack: u64,
    parent_tid: u64,
    child_tid: u64,
    tls: u64,
    sender: Sender<core::result::Result<u64, i64>>,
}

#[derive(FromBytes)]
#[repr(C)]
struct CloneArgs {
    flags: u64,
    pidfd: u64,
    child_tid: u64,
    parent_tid: u64,
    exit_signal: u64,
    stack: u64,
    stack_size: u64,
    tls: u64,
    set_tid: u64,
    set_tid_size: u64,
    cgroup: u64,
}

const _: () = assert!(size_of::<CloneArgs>() == 88);

pub(super) fn clone(control: &mut X64rtControl, arguments: [u64; 6]) -> Option<*mut X64rtControl> {
    let flags = arguments[0];
    if flags & X64_CLONE_SETTLS != 0 && arguments[4] > MAX_X64_USER_ADDRESS {
        set_result(control, Err(error_number(libc::EPERM)));
        return None;
    }
    if flags & X64_CLONE_THREAD == 0 {
        if flags & X64_CLONE_VM != 0 {
            if flags & X64_CLONE_VFORK != 0 && arguments[1] == 0 {
                return vfork(control);
            }
            set_result(control, Err(error_number(libc::ENOSYS)));
            return None;
        }
        let start = ProcessStart {
            stack: (arguments[1] != 0).then_some(arguments[1]),
            tls: (flags & X64_CLONE_SETTLS != 0).then_some(arguments[4]),
            actions_from: super::current_pid(),
            clear_sighand: false,
        };
        if start.stack.is_some() || start.tls.is_some() {
            return clone_with_runtime_stack(
                control,
                libc::SYS_clone,
                start,
                false,
                false,
                move |stack, _child| {
                    let mut arguments = arguments;
                    arguments[0] &= !X64_CLONE_SETTLS;
                    arguments[1] = stack;
                    arguments[4] = 0;
                    arguments
                },
            );
        }
        let result = call(libc::SYS_clone, arguments);
        return finish_process_clone(control, result, start);
    }
    let result = if flags & !SUPPORTED_THREAD != 0
        || flags & SHARED_THREAD != SHARED_THREAD
        || arguments[1] == 0
    {
        Err(error_number(libc::ENOSYS))
    } else {
        spawn(control, flags, arguments)
    };
    set_result(control, result);
    None
}

pub(super) fn vfork(control: &mut X64rtControl) -> Option<*mut X64rtControl> {
    clone_with_runtime_stack(
        control,
        libc::SYS_clone,
        ProcessStart::default(),
        true,
        true,
        |stack, _child| {
            [
                (libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD) as u64,
                stack,
                0,
                0,
                0,
                0,
            ]
        },
    )
}

struct VmChild {
    control: *mut X64rtControl,
    start: ProcessStart,
    receiver: Option<std::sync::mpsc::Receiver<()>>,
    native_args: Option<CloneArgs>,
}

fn clone_with_runtime_stack(
    control: &mut X64rtControl,
    number: libc::c_long,
    start: ProcessStart,
    shared: bool,
    vfork: bool,
    make_arguments: impl FnOnce(u64, &mut VmChild) -> [u64; 6],
) -> Option<*mut X64rtControl> {
    let mut start = start;
    start.actions_from = super::current_pid();
    let stack = call(
        libc::SYS_mmap,
        [
            0,
            RUNTIME_STACK_BYTES,
            (libc::PROT_READ | libc::PROT_WRITE) as u64,
            (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64,
            -1_i64 as u64,
            0,
        ],
    );
    let base = match stack {
        Ok(base) => base,
        Err(error) => {
            set_result(control, Err(error));
            return None;
        }
    };
    let (sender, receiver) = if shared && !vfork {
        let (sender, receiver) = channel();
        (Some(sender), Some(receiver))
    } else {
        (None, None)
    };
    let mut child = Box::new(VmChild {
        control,
        start,
        receiver,
        native_args: None,
    });
    let arguments = make_arguments(base + RUNTIME_STACK_BYTES, child.as_mut());
    let raw = Box::into_raw(child);
    let result: i64;
    // SAFETY: A64 运行时栈在 clone 期间映射；共享地址空间时登记到等待回收，
    // 非共享时父副本立即回收。VmChild 在成功后归子任务，失败由本函数收回。
    unsafe {
        core::arch::asm!(
            "svc #0",
            "cbz x0, 1f",
            "b 2f",
            "1:",
            "mov x0, x5",
            "mov x1, x6",
            "mov x2, x7",
            "bl {child}",
            "2:",
            child = sym vm_child,
            inout("x0") arguments[0] as i64 => result,
            in("x1") arguments[1],
            in("x2") arguments[2],
            in("x3") arguments[3],
            in("x4") arguments[4],
            in("x5") raw,
            in("x6") start.stack.unwrap_or(u64::MAX),
            in("x7") start.tls.unwrap_or(u64::MAX),
            in("x8") number,
        );
    }
    finish_parent_clone(control, result, raw, base, shared, sender);
    None
}

fn finish_parent_clone(
    control: &mut X64rtControl,
    result: i64,
    raw: *mut VmChild,
    base: u64,
    shared: bool,
    sender: Option<Sender<()>>,
) {
    if result < 0 {
        // SAFETY: clone 失败，raw 尚未交给子任务。
        drop(unsafe { Box::from_raw(raw) });
        if let Err(error) = call(libc::SYS_munmap, [base, RUNTIME_STACK_BYTES, 0, 0, 0, 0]) {
            eprintln!("x64rt: unmap failed VM runtime stack at {base:#x}: {error}");
        }
    } else if shared {
        super::record_process_stack(result as u64, base);
        if let Some(sender) = sender
            && sender.send(()).is_err()
        {
            eprintln!("x64rt: VM child exited before startup handshake");
        }
    } else {
        // SAFETY: 非CLONE_VM子进程持有自己的Box副本；父进程的副本和A64栈可立即回收。
        drop(unsafe { Box::from_raw(raw) });
        if let Err(error) = call(libc::SYS_munmap, [base, RUNTIME_STACK_BYTES, 0, 0, 0, 0]) {
            eprintln!("x64rt: unmap parent runtime stack at {base:#x}: {error}");
        }
    }
    set_result(
        control,
        if result < 0 {
            Err(result)
        } else {
            Ok(result as u64)
        },
    );
}

extern "C" fn vm_child(raw: *mut VmChild) -> ! {
    // SAFETY: raw 来自 clone_with_runtime_stack 的唯一 Box<VmChild>，只由这个子任务接收一次。
    let child = *unsafe { Box::from_raw(raw) };
    if let Some(receiver) = child.receiver
        && receiver.recv().is_err()
    {
        std::process::exit(127);
    }
    // SAFETY: 原控制块在当前子任务的地址空间中保持存活；进入guest前复制出独立控制块。
    let control = unsafe { &mut *child.control };
    let Some(next) = finish_process_clone(control, Ok(0), child.start) else {
        std::process::exit(127);
    };
    // SAFETY: next 是当前子任务注册并持有的独立控制块。
    unsafe { super::gate::enter(&mut *next) }
}

fn clone3_with_runtime_stack(
    control: &mut X64rtControl,
    args: CloneArgs,
    start: ProcessStart,
    shared: bool,
) -> Option<*mut X64rtControl> {
    let vfork = args.flags & X64_CLONE_VFORK != 0;
    clone_with_runtime_stack(
        control,
        libc::SYS_clone3,
        start,
        shared,
        vfork,
        move |stack, child| {
            let mut args = args;
            args.flags &= !(X64_CLONE_SETTLS | X64_CLONE_CLEAR_SIGHAND);
            args.stack = stack;
            args.stack_size = RUNTIME_STACK_BYTES;
            args.tls = 0;
            let args = child.native_args.insert(args);
            [
                &raw const *args as u64,
                size_of::<CloneArgs>() as u64,
                0,
                0,
                0,
                0,
            ]
        },
    )
}

pub(super) fn clone3(
    control: &mut X64rtControl,
    address: u64,
    size: u64,
) -> Option<*mut X64rtControl> {
    match clone3_inner(control, address, size) {
        Ok(next) => next,
        Err(error) => {
            set_result(control, Err(error));
            None
        }
    }
}

fn clone3_inner(
    control: &mut X64rtControl,
    address: u64,
    size: u64,
) -> core::result::Result<Option<*mut X64rtControl>, i64> {
    if size != size_of::<CloneArgs>() as u64 {
        return Err(error_number(libc::EINVAL));
    }
    let mut bytes = [0; size_of::<CloneArgs>()];
    copy_from_user(address, &mut bytes)?;
    let args = CloneArgs::read_from_bytes(&bytes).map_err(|_| error_number(libc::EFAULT))?;
    if args.flags & X64_CLONE_SETTLS != 0 && args.tls > MAX_X64_USER_ADDRESS {
        return Err(error_number(libc::EPERM));
    }
    if args.flags & (X64_CLONE_SIGHAND | X64_CLONE_CLEAR_SIGHAND)
        == X64_CLONE_SIGHAND | X64_CLONE_CLEAR_SIGHAND
    {
        return Err(error_number(libc::EINVAL));
    }
    if (args.stack == 0) != (args.stack_size == 0) {
        return Err(error_number(libc::EINVAL));
    }
    let child_stack = args
        .stack
        .checked_add(args.stack_size)
        .ok_or_else(|| error_number(libc::EINVAL))?;
    if args.flags & (X64_CLONE_THREAD | X64_CLONE_VM) == 0 {
        let start = ProcessStart {
            stack: (child_stack != 0).then_some(child_stack),
            tls: (args.flags & X64_CLONE_SETTLS != 0).then_some(args.tls),
            actions_from: super::current_pid(),
            clear_sighand: args.flags & X64_CLONE_CLEAR_SIGHAND != 0,
        };
        if start.stack.is_some() || start.tls.is_some() || start.clear_sighand {
            return Ok(clone3_with_runtime_stack(control, args, start, false));
        }
        let result = call(libc::SYS_clone3, [address, size, 0, 0, 0, 0]);
        return Ok(finish_process_clone(control, result, start));
    }
    if args.pidfd != 0 || args.set_tid != 0 || args.set_tid_size != 0 || args.cgroup != 0 {
        return Err(error_number(libc::ENOSYS));
    }
    if args.flags & 0xff != 0 || args.exit_signal > 64 {
        return Err(error_number(libc::EINVAL));
    }
    if args.flags & X64_CLONE_THREAD == 0 {
        let start = ProcessStart {
            stack: (child_stack != 0).then_some(child_stack),
            tls: (args.flags & X64_CLONE_SETTLS != 0).then_some(args.tls),
            actions_from: 0,
            clear_sighand: args.flags & X64_CLONE_CLEAR_SIGHAND != 0,
        };
        return Ok(clone3_with_runtime_stack(control, args, start, true));
    }
    if args.exit_signal != 0 || args.stack == 0 || args.stack_size == 0 {
        return Err(error_number(libc::EINVAL));
    }
    Ok(clone(
        control,
        [
            args.flags | args.exit_signal,
            child_stack,
            args.parent_tid,
            args.child_tid,
            args.tls,
            0,
        ],
    ))
}

fn finish_process_clone(
    control: &mut X64rtControl,
    result: Result,
    start: ProcessStart,
) -> Option<*mut X64rtControl> {
    match result {
        Ok(0) => {
            if let Err(error) =
                super::signal::clone_dispositions(start.actions_from, start.clear_sighand)
            {
                eprintln!("x64rt: clone signal dispositions: {error}");
                std::process::exit(127);
            }
            let mut child = Box::new(control.clone());
            child.x64.gpr[X64RT_RAX] = 0;
            if let Some(stack) = start.stack {
                child.x64.gpr[X64RT_RSP] = stack;
            }
            if let Some(tls) = start.tls {
                child.x64.tls[FS] = tls;
            }
            super::install_control(child.as_mut(), true);
            Some(Box::into_raw(child))
        }
        Ok(pid) => {
            control.x64.gpr[X64RT_RAX] = pid;
            None
        }
        Err(error) => {
            control.x64.gpr[X64RT_RAX] = error as u64;
            None
        }
    }
}

fn set_result(control: &mut X64rtControl, result: Result) {
    control.x64.gpr[X64RT_RAX] = match result {
        Ok(value) => value,
        Err(error) => error as u64,
    };
}

fn spawn(control: &X64rtControl, flags: u64, arguments: [u64; 6]) -> Result {
    let mut attr = MaybeUninit::<libc::pthread_attr_t>::uninit();
    // SAFETY: attr 指向可写存储；成功后由 pthread_attr_destroy 配对释放。
    let error = unsafe { libc::pthread_attr_init(attr.as_mut_ptr()) };
    if error != 0 {
        return Err(-i64::from(error));
    }
    // SAFETY: 上一步已完整初始化 attr。
    let mut attr = unsafe { attr.assume_init() };
    // SAFETY: attr 仍有效；分离态确保 x64 线程退出时由 A64 libc 回收原生资源。
    let error =
        unsafe { libc::pthread_attr_setdetachstate(&mut attr, libc::PTHREAD_CREATE_DETACHED) };
    if error != 0 {
        // SAFETY: attr 已初始化且尚未用于创建线程。
        unsafe { libc::pthread_attr_destroy(&mut attr) };
        return Err(-i64::from(error));
    }
    let (sender, receiver) = channel();
    let start = Box::new(ThreadStart {
        state: control.x64.clone(),
        flags,
        child_stack: arguments[1],
        parent_tid: arguments[2],
        child_tid: arguments[3],
        tls: arguments[4],
        sender,
    });
    let raw = Box::into_raw(start);
    let mut thread = MaybeUninit::<libc::pthread_t>::uninit();
    // SAFETY: attr 有效，entry 符合 ABI；raw 在成功后归子线程，失败时由本函数收回。
    let error = unsafe {
        libc::pthread_create(
            thread.as_mut_ptr(),
            &attr,
            thread_entry,
            raw.cast::<libc::c_void>(),
        )
    };
    // SAFETY: attr 不再被新线程使用，pthread_create 已复制所需属性。
    let destroy_error = unsafe { libc::pthread_attr_destroy(&mut attr) };
    if destroy_error != 0 {
        eprintln!("x64rt: pthread_attr_destroy failed: {destroy_error}");
    }
    if error != 0 {
        // SAFETY: pthread_create 失败，raw 没有交给子线程。
        drop(unsafe { Box::from_raw(raw) });
        return Err(-i64::from(error));
    }
    match receiver.recv() {
        Ok(result) => result,
        Err(_) => Err(error_number(libc::EIO)),
    }
}

extern "C" fn thread_entry(raw: *mut libc::c_void) -> *mut libc::c_void {
    // SAFETY: raw 来自 spawn 的唯一 Box<ThreadStart>，只由该子线程接收一次。
    let start = *unsafe { Box::from_raw(raw.cast::<ThreadStart>()) };
    let ThreadStart {
        mut state,
        flags,
        child_stack,
        parent_tid,
        child_tid,
        tls,
        sender,
    } = start;
    match prepare(flags, parent_tid, child_tid) {
        Ok(tid) => {
            if sender.send(Ok(tid)).is_err() {
                return std::ptr::null_mut();
            }
            drop(sender);
            state.gpr[X64RT_RAX] = 0;
            state.gpr[X64RT_RSP] = child_stack;
            if flags & X64_CLONE_SETTLS != 0 {
                state.tls[FS] = tls;
            }
            let mut control = Box::new(X64rtControl::new(
                super::gate::syscall_gate as *const () as u64,
                super::gate::fault_gate as *const () as u64,
            ));
            control.x64 = state;
            super::install_control(control.as_mut(), true);
            super::gate::enter(control.as_mut())
        }
        Err(error) => {
            let _ = sender.send(Err(error));
            std::ptr::null_mut()
        }
    }
}

fn prepare(flags: u64, parent_tid: u64, child_tid: u64) -> Result {
    let tid = call(libc::SYS_gettid, [0; 6])?;
    if flags & X64_CLONE_PARENT_SETTID != 0 {
        copy_to_user(parent_tid, &tid.to_ne_bytes())?;
    }
    if flags & X64_CLONE_CHILD_SETTID != 0 {
        copy_to_user(child_tid, &tid.to_ne_bytes())?;
    }
    CURRENT.with(|current| {
        current.set(CurrentThread {
            managed: true,
            clear_tid: if flags & X64_CLONE_CHILD_CLEARTID != 0 {
                child_tid
            } else {
                0
            },
        });
    });
    Ok(tid)
}

pub(super) fn wait4(arguments: [u64; 6]) -> Result {
    let result = call(libc::SYS_wait4, arguments);
    if let Ok(pid) = result {
        reap_runtime_stack(pid);
    }
    result
}

pub(super) fn waitid(arguments: [u64; 6]) -> Result {
    let result = call(libc::SYS_waitid, arguments)?;
    let mut pid = 0;
    if arguments[2] != 0 {
        let mut bytes = [0; 16];
        copy_from_user(arguments[2], &mut bytes)?;
        pid = u32::from_ne_bytes(bytes[12..16].try_into().unwrap()) as u64;
    } else if arguments[0] == 1 {
        pid = arguments[1];
    }
    reap_runtime_stack(pid);
    Ok(result)
}

fn reap_runtime_stack(pid: u64) {
    if pid > 0
        && let Some(base) = super::reap_process_stack(pid)
        && let Err(error) = call(libc::SYS_munmap, [base, RUNTIME_STACK_BYTES, 0, 0, 0, 0])
    {
        eprintln!("x64rt: unmap reaped vfork runtime stack at {base:#x}: {error}");
    }
}

pub(super) fn exit(status: u64) -> ! {
    let current = CURRENT.with(|current| current.get());
    if current.clear_tid != 0 {
        if let Err(error) = copy_to_user(current.clear_tid, &0u64.to_ne_bytes()) {
            eprintln!(
                "x64rt: clear child tid at {:#x} failed: {error}",
                current.clear_tid
            );
        }
        if let Err(error) = call(
            libc::SYS_futex,
            [current.clear_tid, FUTEX_WAKE, i32::MAX as u64, 0, 0, 0],
        ) {
            eprintln!(
                "x64rt: wake child tid at {:#x} failed: {error}",
                current.clear_tid
            );
        }
    }
    if !current.managed {
        super::signal::remove_dispositions();
    }
    let (control, owned) = super::take_current_control();
    if owned && !control.is_null() {
        // SAFETY: 当前任务拥有该 Box；x64 已退出，控制块不会再进入 shim。
        drop(unsafe { Box::from_raw(control) });
    }
    if current.managed {
        // SAFETY: managed 仅在线程入口的 A64 pthread 中设置；pthread_exit 回收其原生栈/TLS。
        unsafe { libc::pthread_exit(std::ptr::null_mut()) }
    }
    match call(libc::SYS_exit, [status, 0, 0, 0, 0, 0]) {
        Ok(_) => eprintln!("x64rt: exit syscall returned unexpectedly"),
        Err(error) => eprintln!("x64rt: exit syscall failed: {error}"),
    }
    std::process::exit(127)
}
