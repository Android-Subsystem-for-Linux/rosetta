//! Rosetta 的启动编排；各原生副作用分别归 loader、stack 和 gate。
mod gate;
mod loader;
mod stack;
mod syscall;

use crate::abi::{X64RT_RSP, X64rtControl};
use loader::Loader;
use stack::GuestStack;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub struct Rosetta {
    program: PathBuf,
    arguments: Vec<OsString>,
    environment: Vec<OsString>,
}

impl Rosetta {
    pub fn from_env() -> Result<Self, String> {
        let mut input = std::env::args_os();
        let _rosetta = input.next();
        let program = input.next().ok_or_else(|| {
            "usage: /sys/kernel/x64rt/rosetta X64_PROGRAM [ARGUMENT ...]".to_string()
        })?;
        let arguments = std::iter::once(program.clone())
            .chain(input)
            .collect::<Vec<_>>();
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
        })
    }

    pub fn run(self) -> Result<(), String> {
        let image = Loader::open(&self.program)?.map(false)?;
        let interpreter = match image.interpreter.as_deref() {
            Some(path) => Some(Loader::open(Path::new(path))?.map(true)?),
            None => None,
        };
        let entry = interpreter
            .as_ref()
            .map_or(image.entry, |image| image.entry);
        let base = interpreter.as_ref().map_or(0, |image| image.load_bias);
        let stack = GuestStack::new()?.finish(&self.arguments, &self.environment, &image, base)?;
        let mut control = Box::new(X64rtControl::new(
            gate::syscall_gate as *const () as u64,
            gate::fault_gate as *const () as u64,
        ));
        control.x64.pc = entry;
        control.x64.gpr[X64RT_RSP] = stack;
        control.x64.flags = 0x202;
        gate::enter(control.as_mut())
    }
}
