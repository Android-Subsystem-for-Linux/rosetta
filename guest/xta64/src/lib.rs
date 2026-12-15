//! xta64：由 Box64 兼容层与 `/dev/shim` 执行入口构成的 x64 运行环境。
//!
//! Box64 负责 ELF 装载、动态链接、A64 库 wrapping、ABI、回调、信号与线程；所有 x64
//! 与 A64 指令由 shim 执行。本 crate 实现 Box64 的执行入口 `Run`、浮点状态转换、
//! bridge 直接调用登记与信号同步，C 侧类型和函数由 bindgen 从 Box64 的真实头文件生成。

#[cfg(feature = "loader")]
pub mod bridges;
#[cfg(feature = "loader")]
pub mod callback;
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

#[cfg(feature = "loader")]
const INTERP_SLOT_MAGIC: &[u8; 24] = b"ROSETTA_XTA64_INTERP_V1\0";

/// 只读段中预留的解释器路径槽位，由 `xta64-build` 在链接后写入客体 `PT_INTERP` 路径，
/// 无需宿主 `patchelf` 也不改变 `PT_LOAD` 段布局。
#[cfg(feature = "loader")]
#[used]
#[unsafe(no_mangle)]
pub static xta64_interp_slot: [u8; 256] = {
    let mut slot = [0u8; 256];
    let mut i = 0;
    while i < INTERP_SLOT_MAGIC.len() {
        slot[i] = INTERP_SLOT_MAGIC[i];
        i += 1;
    }
    slot
};
