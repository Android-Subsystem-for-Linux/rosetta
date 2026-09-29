//! 项目私有常量(库常数没有的项目语义值)。
//! 操作系统/UAPI/信号/errno/futex 等一律用 libc 常量,不在此重复。

/// 边界检查失败时抛给 sentry 的 BRK 立即数(fault_sites 标签)。
pub(crate) const BRK_TAG_BOUNDS: u16 = 0x436;
/// 拒译(未支持指令)的 BRK 立即数。
pub(crate) const BRK_TAG_UNSUPPORTED: u16 = 0x437;

/// Linux UAPI 的 siginfo.si_code(libc 未导出此值)。
pub(crate) const SEGV_MAPERR: i32 = 1;

/// 合成给 sentry 的数据中止 ESR(写位按 FaultKind 追加)。
pub(crate) const ESR_DATA_ABORT: u64 = 0x9200_0007;
/// 数据中止 ESR 的写位。
pub(crate) const ESR_WRITE: u64 = 1 << 6;
/// 合成给 sentry 的取指中止 ESR。
pub(crate) const ESR_INSN_ABORT: u64 = 0x8200_0007;

/// 故障执行端的进程退出码(fatal;监督者据此识别非自然死亡)。
pub(crate) const FATAL_EXIT_CODE: i32 = 125;
