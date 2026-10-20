//! 单线程原生执行边界：活动登记、现场与冷退出由同一个执行者负责。
use super::{Executable, Fault, signal};
use crate::{ir::ExitKind, state::Frame};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Boundary(ExitKind),
    Fault(Fault),
}

pub struct ExecutionThread {
    registration: signal::Registration,
}

impl ExecutionThread {
    pub fn new() -> io::Result<Self> {
        #[cfg(target_os = "android")]
        android_logger::init_once(
            android_logger::Config::default()
                .with_tag("shim")
                .with_max_level(log::LevelFilter::Info),
        );
        Ok(Self {
            registration: signal::Registration::new()?,
        })
    }

    /// 执行已编译代码，冷边界完整保存当前支持的架构现场。
    ///
    /// # Safety
    /// window_base 必须按 32 字节对齐，指向调用方独占并保持存活的 guest 地址窗口。所有
    /// guest 地址只能访问该窗口或产生宿主故障，不能指向宿主对象；代码不并发修改，程序必须终止。
    /// 同步故障返回 Stop::Fault；异步中断与 systrap 尚未接入，不能用作产品执行入口。
    pub unsafe fn run(
        &mut self,
        executable: &Executable,
        frame: &mut Frame,
        window_base: u64,
    ) -> io::Result<Stop> {
        if frame.isa() != executable.artifact.source().isa() {
            return Err(io::Error::other("frame ISA differs from artifact"));
        }
        // 当前 SIMD Q pair 最宽为 32 字节。平移必须保留天然对齐及
        // 对齐块边界，不能因窗口基址改变原生访存的原子性条件。
        if !window_base.is_multiple_of(32) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guest address window must be 32-byte aligned",
            ));
        }
        frame.window_base = window_base;
        frame.pc = executable.artifact.source().start();
        let address = unsafe {
            executable
                .mapping
                .execute
                .as_ptr()
                .cast::<u8>()
                .add(executable.offset)
        };
        let fault = unsafe { self.registration.execute(executable, frame, address as u64) };
        frame.host_sp = 0;
        frame.entry = 0;
        if let Some(fault) = fault? {
            return Ok(Stop::Fault(fault));
        }
        frame.materialize_flags().map_err(io::Error::other)?;
        let (kind, _) = ExitKind::decode(frame.exit).map_err(io::Error::other)?;
        let software_fault = match kind {
            ExitKind::StackAlignment => Some((libc::SIGBUS, libc::BUS_ADRALN, frame.sp)),
            ExitKind::UndefinedInstruction => Some((
                libc::SIGILL,
                linux_raw_sys::general::ILL_ILLOPC as i32,
                frame.pc,
            )),
            _ => None,
        };
        if let Some((signal, code, address)) = software_fault {
            if frame.isa() != crate::source::Isa::A64 {
                return Err(io::Error::other("A64 software fault requires an A64 frame"));
            }
            return Ok(Stop::Fault(Fault {
                signal,
                code,
                address,
                native_pc: None,
                syndrome: None,
            }));
        }
        if frame.isa() == crate::source::Isa::X64 && kind == ExitKind::Syscall {
            frame.gpr[1] = frame.pc;
            frame.gpr[11] = frame.flags;
        }
        Ok(Stop::Boundary(kind))
    }
}
