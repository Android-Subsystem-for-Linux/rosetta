//! xta64（X86/X64 to A64）：由 Box64/Box32 兼容层与 `/dev/xta64` 执行入口构成的 x86/x64 运行环境。
//!
//! Box64/Box32 负责 ELF32/ELF64 装载、动态链接、A64 库 wrapping、ABI、回调、信号与线程；
//! 所有 x86、x64 与 A64 指令由 shim 执行。本 crate 实现 Box64 的执行入口 `Run`、浮点状态转换、
//! bridge 直接调用登记与信号同步，C 侧类型和函数由 bindgen 从 Box64 的真实头文件生成。

#[cfg(feature = "loader")]
pub mod bridges;
#[cfg(feature = "loader")]
pub mod callback;
pub mod cpuinfo;
#[cfg(feature = "loader")]
pub mod execution;
#[cfg(feature = "loader")]
pub mod exports;
pub mod ffi;
pub mod floating;
#[cfg(feature = "loader")]
pub mod run;
#[cfg(feature = "loader")]
pub mod signals;
#[cfg(feature = "loader")]
pub mod syscalls;
