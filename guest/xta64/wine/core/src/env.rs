//! 纯 `no_std` Windows/Wine PEB 环境块解析与宿主 `FEAT_LRCPC` 默认 TSO 策略。
//!
//! ARM64EC（`asl.xtajit64.dll`）与 WoW64（`asl.xtajit.dll` 64 位宿主侧）共用同一 64 位
//! `TEB(x18) -> PEB(+0x60) -> ProcessParameters(+0x20) -> Environment(+0x80)` 与
//! `EnvironmentSize(+0x3f0)` 布局。Wine 11.16 `start_main_thread()` 在 `load_ntdll()` 之前
//! 先执行 `virtual_map_user_shared_data()` 将共享节映射至 `0x7ffe0000`，再在
//! `init_startup_info() -> run_wineboot() -> virtual_init_user_shared_data() -> init_shared_data_cpuinfo()`
//! 中通过 `getauxval(AT_HWCAP)` 写入 `KUSER_SHARED_DATA+0x274+45`
//! （`PF_ARM_V83_LRCPC_INSTRUCTIONS_AVAILABLE`，后续进程等待 `__wineboot_event` 完成），
//! 因此 `ProcessInit()`/`BTCpuProcessInit()` 可直接安全读取两者。

use asl_abi_shim::{EXECUTION_CPU_DEFAULT, EXECUTION_CPU_DISABLE_AVX, ExecutionTsoMode};

const KEY_TSO: &[u8] = b"ASL_XTA64_TSO";
const KEY_DISABLE_AVX: &[u8] = b"ASL_XTA64_DISABLE_AVX";

#[cfg(all(
    target_os = "windows",
    any(target_arch = "aarch64", target_arch = "arm64ec")
))]
const MAX_ENV_UNITS: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvError {
    InvalidTsoMode,
    InvalidDisableAvx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WineRuntimeConfig {
    pub tso_mode: ExecutionTsoMode,
    pub disable_avx: bool,
}

impl WineRuntimeConfig {
    #[inline]
    pub const fn default_for_host(has_lrcpc: bool) -> Self {
        Self {
            tso_mode: default_tso_mode(has_lrcpc),
            disable_avx: false,
        }
    }

    #[inline]
    pub const fn cpu_features(self) -> u32 {
        if self.disable_avx {
            EXECUTION_CPU_DISABLE_AVX
        } else {
            EXECUTION_CPU_DEFAULT
        }
    }
}

/// Wine 默认 TSO 策略（对齐 FEX-Emu）：ARMv8.3+（`FEAT_LRCPC`）默认 `ScalarTso`（2），
/// 否则退化为 `StoreRelease`（1）。
#[inline]
pub const fn default_tso_mode(has_lrcpc: bool) -> ExecutionTsoMode {
    if has_lrcpc {
        ExecutionTsoMode::ScalarTso
    } else {
        ExecutionTsoMode::StoreRelease
    }
}

#[inline]
const fn eq_ascii_ignore_case(units: &[u16], ascii_upper: &[u8]) -> bool {
    if units.len() != ascii_upper.len() {
        return false;
    }
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if u > 0x7f {
            return false;
        }
        let b = u as u8;
        let upper = if b.is_ascii_lowercase() { b - 32 } else { b };
        if upper != ascii_upper[i] {
            return false;
        }
        i += 1;
    }
    true
}

fn parse_tso_value(val: &[u16], has_lrcpc: bool) -> Result<ExecutionTsoMode, EnvError> {
    match val {
        [] => Ok(default_tso_mode(has_lrcpc)),
        [c] if *c == u16::from(b'0') => Ok(ExecutionTsoMode::Relaxed),
        [c] if *c == u16::from(b'1') => Ok(ExecutionTsoMode::StoreRelease),
        [c] if *c == u16::from(b'2') => Ok(ExecutionTsoMode::ScalarTso),
        [c] if *c == u16::from(b'3') => Ok(ExecutionTsoMode::Full),
        _ => Err(EnvError::InvalidTsoMode),
    }
}

fn parse_disable_avx_value(val: &[u16]) -> Result<bool, EnvError> {
    match val {
        [] => Ok(false),
        [c] if *c == u16::from(b'0') => Ok(false),
        [c] if *c == u16::from(b'1') => Ok(true),
        _ => Err(EnvError::InvalidDisableAvx),
    }
}

/// 从 Windows UTF-16LE 双 NUL 终止环境块切片解析 `ASL_XTA64_TSO` 与 `ASL_XTA64_DISABLE_AVX`。
///
/// 键名按 Windows 约定 ASCII 大小写不敏感，重复键以首次出现为准（同 `RtlQueryEnvironmentVariable`），
/// 跳过 `=C:=...` 类特殊驱动器目录项；显式设置非法值时返回 `Err`（绝不静默回退）。
pub fn parse_env_block(units: &[u16], has_lrcpc: bool) -> Result<WineRuntimeConfig, EnvError> {
    let mut cfg = WineRuntimeConfig::default_for_host(has_lrcpc);
    let mut seen_tso = false;
    let mut seen_disable_avx = false;
    let mut pos = 0usize;

    while pos < units.len() {
        if units[pos] == 0 {
            break;
        }
        let start = pos;
        while pos < units.len() && units[pos] != 0 {
            pos += 1;
        }
        let entry = &units[start..pos];
        if pos < units.len() {
            pos += 1; // 跳过单条末尾 NUL
        }
        if entry.is_empty() || entry[0] == u16::from(b'=') {
            continue;
        }
        let Some(eq) = entry.iter().position(|&u| u == u16::from(b'=')) else {
            continue;
        };
        let key = &entry[..eq];
        let val = &entry[eq + 1..];
        if !seen_tso && eq_ascii_ignore_case(key, KEY_TSO) {
            cfg.tso_mode = parse_tso_value(val, has_lrcpc)?;
            seen_tso = true;
        } else if !seen_disable_avx && eq_ascii_ignore_case(key, KEY_DISABLE_AVX) {
            cfg.disable_avx = parse_disable_avx_value(val)?;
            seen_disable_avx = true;
        }
        if seen_tso && seen_disable_avx {
            break;
        }
    }
    Ok(cfg)
}

/// 读取 Wine 11.16 `KUSER_SHARED_DATA.ProcessorFeatures[PF_ARM_V83_LRCPC_INSTRUCTIONS_AVAILABLE]`。
///
/// # Safety
///
/// 仅可在 Wine 11.16 完成 `virtual_map_user_shared_data()` 与 `init_startup_info()` 后调用。
#[cfg(all(
    target_os = "windows",
    any(target_arch = "aarch64", target_arch = "arm64ec")
))]
pub unsafe fn host_has_lrcpc() -> bool {
    use crate::abi::{
        KUSER_SHARED_DATA_ADDR, KUSER_SHARED_DATA_PROCESSOR_FEATURES_OFFSET,
        PF_ARM_V83_LRCPC_INSTRUCTIONS_AVAILABLE,
    };
    let addr = KUSER_SHARED_DATA_ADDR
        + KUSER_SHARED_DATA_PROCESSOR_FEATURES_OFFSET
        + PF_ARM_V83_LRCPC_INSTRUCTIONS_AVAILABLE;
    // SAFETY: Wine 11.16 在 `start_main_thread()` 中先通过 `virtual_map_user_shared_data()` 将只读
    // `KUSER_SHARED_DATA` 映射至固定地址 `0x7ffe0000`，随后经 `init_startup_info() -> run_wineboot()
    // -> virtual_init_user_shared_data() -> init_shared_data_cpuinfo()` 填入 `ProcessorFeatures[45]`
    // （后续进程等待 `__wineboot_event` 就绪），均早于 `load_ntdll()` / `ProcessInit()` / `BTCpuProcessInit()`。
    unsafe { (addr as *const u8).read() != 0 }
}

/// 逐元素扫描双 NUL 终止环境块的精确 UTF-16 码元长度，绝不越过双 NUL 终止符或 `max_units`。
///
/// # Safety
///
/// `env_ptr` 必须指向以双 NUL 终止（或在 `max_units` 边界内全部可读）的有效 UTF-16LE 环境块。
#[cfg(any(
    test,
    all(
        target_os = "windows",
        any(target_arch = "aarch64", target_arch = "arm64ec")
    )
))]
unsafe fn env_block_len(env_ptr: *const u16, max_units: usize) -> usize {
    let mut i = 0usize;
    while i < max_units {
        // SAFETY: 见函数前提；首次遇到项首 0 即双 NUL 结束，立即返回不再多读。
        let first = unsafe { env_ptr.add(i).read() };
        if first == 0 {
            return i + 1;
        }
        i += 1;
        while i < max_units {
            // SAFETY: 同上。
            let ch = unsafe { env_ptr.add(i).read() };
            i += 1;
            if ch == 0 {
                break;
            }
        }
    }
    max_units
}

/// 从当前进程 `TEB -> PEB -> ProcessParameters -> Environment` 读取运行时配置。
///
/// # Safety
///
/// 仅可在 Wine 进程 `ProcessInit()` 或 `BTCpuProcessInit()` 中调用（此时 `KUSER_SHARED_DATA`
/// 与 `PEB->ProcessParameters` 均已由 Wine `start_main_thread()` 初始化完成）。
#[cfg(all(
    target_os = "windows",
    any(target_arch = "aarch64", target_arch = "arm64ec")
))]
pub unsafe fn read_process_config() -> Result<WineRuntimeConfig, EnvError> {
    use crate::abi::{
        PEB_PROCESS_PARAMETERS_OFFSET, PROCESS_PARAMETERS_ENVIRONMENT_OFFSET,
        PROCESS_PARAMETERS_ENVIRONMENT_SIZE_OFFSET, TEB_PEB_OFFSET,
    };
    // SAFETY: 见函数前提；每级指针显式判空后再解引用，且仅扫描至双 NUL / `EnvironmentSize`。
    unsafe {
        let has_lrcpc = host_has_lrcpc();
        let teb = crate::xta64::current_teb();
        if teb.is_null() {
            return Ok(WineRuntimeConfig::default_for_host(has_lrcpc));
        }
        let peb = teb.add(TEB_PEB_OFFSET).cast::<*const u8>().read();
        if peb.is_null() {
            return Ok(WineRuntimeConfig::default_for_host(has_lrcpc));
        }
        let params = peb
            .add(PEB_PROCESS_PARAMETERS_OFFSET)
            .cast::<*const u8>()
            .read();
        if params.is_null() {
            return Ok(WineRuntimeConfig::default_for_host(has_lrcpc));
        }
        let env_ptr = params
            .add(PROCESS_PARAMETERS_ENVIRONMENT_OFFSET)
            .cast::<*const u16>()
            .read();
        if env_ptr.is_null() {
            return Ok(WineRuntimeConfig::default_for_host(has_lrcpc));
        }
        let env_size_bytes = params
            .add(PROCESS_PARAMETERS_ENVIRONMENT_SIZE_OFFSET)
            .cast::<usize>()
            .read();
        let max_units = if env_size_bytes >= 2 {
            (env_size_bytes / 2).min(MAX_ENV_UNITS)
        } else {
            MAX_ENV_UNITS
        };
        let len = env_block_len(env_ptr, max_units);
        let units = core::slice::from_raw_parts(env_ptr, len);
        parse_env_block(units, has_lrcpc)
    }
}

#[cfg(test)]
mod tests {
    use super::{EnvError, WineRuntimeConfig, parse_env_block};
    use asl_abi_shim::{EXECUTION_CPU_DEFAULT, EXECUTION_CPU_DISABLE_AVX, ExecutionTsoMode};

    fn utf16_env(entries: &[&str]) -> [u16; 256] {
        let mut buf = [0u16; 256];
        let mut pos = 0;
        for entry in entries {
            for b in entry.bytes() {
                buf[pos] = u16::from(b);
                pos += 1;
            }
            buf[pos] = 0;
            pos += 1;
        }
        buf[pos] = 0;
        buf
    }

    #[test]
    fn default_tso_follows_host_lrcpc_and_overrides_work() {
        let empty = utf16_env(&["PATH=C:\\Windows"]);
        assert_eq!(
            parse_env_block(&empty, true),
            Ok(WineRuntimeConfig {
                tso_mode: ExecutionTsoMode::ScalarTso,
                disable_avx: false,
            })
        );
        assert_eq!(
            parse_env_block(&empty, false),
            Ok(WineRuntimeConfig {
                tso_mode: ExecutionTsoMode::StoreRelease,
                disable_avx: false,
            })
        );

        let mixed = utf16_env(&[
            "=C:=C:\\Windows",
            "ASL_XTA64_TSO_EXTRA=9",
            "asl_xta64_tso=3",
            "ASL_XTA64_TSO=0",
            "Asl_Xta64_Disable_Avx=1",
            "ASL_XTA64_DISABLE_AVX=0",
        ]);
        let cfg = parse_env_block(&mixed, false).unwrap();
        assert_eq!(cfg.tso_mode, ExecutionTsoMode::Full);
        assert!(cfg.disable_avx);
        assert_eq!(cfg.cpu_features(), EXECUTION_CPU_DISABLE_AVX);

        let explicit_zero = utf16_env(&["ASL_XTA64_TSO=0", "ASL_XTA64_DISABLE_AVX=0"]);
        let cfg0 = parse_env_block(&explicit_zero, true).unwrap();
        assert_eq!(cfg0.tso_mode, ExecutionTsoMode::Relaxed);
        assert!(!cfg0.disable_avx);
        assert_eq!(cfg0.cpu_features(), EXECUTION_CPU_DEFAULT);

        let empty_vals = utf16_env(&["ASL_XTA64_TSO=", "ASL_XTA64_DISABLE_AVX="]);
        assert_eq!(
            parse_env_block(&empty_vals, true),
            Ok(WineRuntimeConfig::default_for_host(true))
        );
    }

    #[test]
    fn stops_at_double_nul_and_rejects_invalid_values() {
        let mut with_tail = utf16_env(&["ASL_XTA64_TSO=1"]);
        let tail_start = "ASL_XTA64_TSO=1".len() + 2;
        for (i, b) in b"ASL_XTA64_DISABLE_AVX=1\0\0".iter().enumerate() {
            with_tail[tail_start + i] = u16::from(*b);
        }
        assert_eq!(
            parse_env_block(&with_tail, true),
            Ok(WineRuntimeConfig {
                tso_mode: ExecutionTsoMode::StoreRelease,
                disable_avx: false,
            })
        );

        assert_eq!(
            parse_env_block(&utf16_env(&["ASL_XTA64_TSO=4"]), true),
            Err(EnvError::InvalidTsoMode)
        );
        assert_eq!(
            parse_env_block(&utf16_env(&["ASL_XTA64_TSO=abc"]), true),
            Err(EnvError::InvalidTsoMode)
        );
        assert_eq!(
            parse_env_block(&utf16_env(&["ASL_XTA64_DISABLE_AVX=2"]), true),
            Err(EnvError::InvalidDisableAvx)
        );

        let block = utf16_env(&["A=1", "B=2"]);
        // SAFETY: `block` 为栈上双 NUL 终止 UTF-16LE 缓冲区。
        assert_eq!(
            unsafe { super::env_block_len(block.as_ptr(), block.len()) },
            9
        );
        // SAFETY: 同上；在不足双 NUL 的 `max_units` 边界处提前截断。
        assert_eq!(unsafe { super::env_block_len(block.as_ptr(), 5) }, 5);
        let empty = [0u16; 4];
        // SAFETY: 同上。
        assert_eq!(
            unsafe { super::env_block_len(empty.as_ptr(), empty.len()) },
            1
        );
    }
}
