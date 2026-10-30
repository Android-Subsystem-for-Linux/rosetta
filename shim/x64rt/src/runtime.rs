//! Rosetta 的启动编排；各原生副作用分别归 loader、stack 和 gate。
mod brk;
mod exec;
mod gate;
mod loader;
mod signal;
mod stack;
mod syscall;
mod thread;

use crate::abi::{X64RT_RSP, X64rtControl};
use loader::Loader;
use stack::GuestStack;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::fd::{FromRawFd, OwnedFd},
    path::PathBuf,
    sync::Mutex,
};

pub(super) struct ControlSlot {
    pub pointer: u64,
    pub owned: bool,
    pub process_stacks: Vec<(u64, u64)>,
}

static CONTROLS: Mutex<BTreeMap<u64, ControlSlot>> = Mutex::new(BTreeMap::new());

fn current_tid() -> u64 {
    // SAFETY: gettid 没有指针参数或失败状态，返回当前 A64 guest 任务 ID。
    unsafe { libc::syscall(libc::SYS_gettid) as u64 }
}

pub(super) fn current_pid() -> u64 {
    // SAFETY: getpid 没有指针参数或失败状态，返回当前 A64 guest 进程 ID。
    unsafe { libc::syscall(libc::SYS_getpid) as u64 }
}

pub fn current_control() -> *mut X64rtControl {
    CONTROLS
        .lock()
        .expect("x64 control registry poisoned")
        .get(&current_tid())
        .map_or(0, |slot| slot.pointer) as *mut X64rtControl
}

pub(super) fn install_control(control: &mut X64rtControl, owned: bool) {
    CONTROLS
        .lock()
        .expect("x64 control registry poisoned")
        .insert(
            current_tid(),
            ControlSlot {
                pointer: control as *mut X64rtControl as u64,
                owned,
                process_stacks: Vec::new(),
            },
        );
}

pub(super) fn take_current_control() -> (*mut X64rtControl, bool) {
    let slot = CONTROLS
        .lock()
        .expect("x64 control registry poisoned")
        .remove(&current_tid())
        .unwrap_or(ControlSlot {
            pointer: 0,
            owned: false,
            process_stacks: Vec::new(),
        });
    (slot.pointer as *mut X64rtControl, slot.owned)
}

pub(super) fn record_process_stack(pid: u64, base: u64) {
    let mut controls = CONTROLS.lock().expect("x64 control registry poisoned");
    let slot = controls
        .get_mut(&current_tid())
        .expect("vfork parent control is not registered");
    slot.process_stacks.push((pid, base));
}

pub(super) fn reap_process_stack(pid: u64) -> Option<u64> {
    let mut controls = CONTROLS.lock().expect("x64 control registry poisoned");
    let slot = controls.get_mut(&current_tid())?;
    let index = slot
        .process_stacks
        .iter()
        .position(|(child, _)| *child == pid)?;
    Some(slot.process_stacks.remove(index).1)
}

pub struct Rosetta {
    program: PathBuf,
    arguments: Vec<OsString>,
    environment: Vec<OsString>,
    descriptor: Option<OwnedFd>,
}

impl Rosetta {
    pub fn from_env() -> Result<Self, String> {
        let mut input = std::env::args_os();
        let _rosetta = input.next();
        let first = input.next().ok_or_else(|| {
            "usage: /sys/kernel/x64rt/rosetta [--exec] X64_PROGRAM [ARGUMENT ...]".to_string()
        })?;
        let (program, arguments, descriptor) = if first == "--exec" {
            let program = input.next().ok_or_else(|| {
                "usage: /sys/kernel/x64rt/rosetta --exec X64_PROGRAM [ARGUMENT ...]".to_string()
            })?;
            (program, input.collect::<Vec<_>>(), None)
        } else if first == "--exec-fd" {
            let descriptor = input.next().ok_or_else(|| {
                "usage: /sys/kernel/x64rt/rosetta --exec-fd FD EXECFN [ARGUMENT ...]".to_string()
            })?;
            let descriptor = descriptor
                .to_str()
                .and_then(|value| value.parse::<i32>().ok())
                .filter(|fd| *fd >= 0)
                .ok_or_else(|| format!("invalid inherited executable FD: {descriptor:?}"))?;
            let program = input.next().ok_or_else(|| {
                "usage: /sys/kernel/x64rt/rosetta --exec-fd FD EXECFN [ARGUMENT ...]".to_string()
            })?;
            let arguments = input.collect::<Vec<_>>();
            // SAFETY: --exec-fd由当前x64rt的自exec协议创建，新实例独占这个已继承FD。
            let descriptor = Some(unsafe { OwnedFd::from_raw_fd(descriptor) });
            (program, arguments, descriptor)
        } else {
            let arguments = std::iter::once(first.clone())
                .chain(input)
                .collect::<Vec<_>>();
            (first, arguments, None)
        };
        let environment = std::env::vars_os()
            .map(|(key, value)| {
                let mut entry = key;
                entry.push("=");
                entry.push(value);
                entry
            })
            .collect();
        Ok(Self {
            program: PathBuf::from(program),
            arguments,
            environment,
            descriptor,
        })
    }

    pub fn run(mut self) -> Result<(), String> {
        signal::initialize_dispositions()?;
        let loader = if let Some(descriptor) = self.descriptor.take() {
            Loader::from_file(descriptor.into(), &self.program)?
        } else {
            Loader::open(&self.program)?
        };
        let image = loader.map()?;
        brk::initialize(image.program_break);
        let stack =
            GuestStack::new()?.finish(&self.arguments, &self.environment, &image, &self.program)?;
        let mut control = Box::new(X64rtControl::new(
            gate::syscall_gate as *const () as u64,
            gate::fault_gate as *const () as u64,
        ));
        control.x64.pc = image.entry;
        control.x64.gpr[X64RT_RSP] = stack;
        control.x64.flags = 0x202;
        install_control(control.as_mut(), false);
        gate::enter(control.as_mut())
    }
}
