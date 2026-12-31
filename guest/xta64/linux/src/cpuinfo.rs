//! 合成 `/proc/cpuinfo` 内容与 `BOX64_AVX` 档位映射，与 `shim` `CPUID`
//! （`runtime/executor/rust/src/helpers/cpuid.rs`）保持 1:1 一致。

use asl_abi_shim::{EXECUTION_CPU_DEFAULT, EXECUTION_CPU_DISABLE_AVX, EXECUTION_CPU_DISABLE_AVX2};
use std::fmt::Write as _;

/// `BOX64_AVX` 档位：`0` 禁用 AVX、`1` 仅 AVX1/F16C/XSAVE、`2`（默认）全量 AVX2/FMA。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvxLevel {
    Disabled,
    Avx1,
    Avx2,
}

impl AvxLevel {
    pub const fn from_env(value: i32) -> Self {
        match value {
            0 => Self::Disabled,
            1 => Self::Avx1,
            _ => Self::Avx2,
        }
    }

    pub const fn cpu_features(self) -> u32 {
        match self {
            Self::Disabled => EXECUTION_CPU_DISABLE_AVX,
            Self::Avx1 => EXECUTION_CPU_DISABLE_AVX2,
            Self::Avx2 => EXECUTION_CPU_DEFAULT,
        }
    }

    const fn cpuid_level(self) -> u32 {
        match self {
            Self::Disabled => 7,
            Self::Avx1 | Self::Avx2 => 13,
        }
    }
}

/// 生成 `/proc/cpuinfo` 所需的拓扑、频率与特性开关。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuInfoSpec<'a> {
    pub ncpu: u64,
    pub frequency_hz: u64,
    pub bogomips_scaled: u64,
    pub model_name: &'a str,
    pub is_32bits: bool,
    pub avx: AvxLevel,
    pub host_aes: bool,
    pub host_pmull: bool,
}

/// 按 `shim` `CPUID` 能力矩阵生成空格分隔的 `/proc/cpuinfo` `flags` 字符串。
pub fn format_flags(is_32bits: bool, avx: AvxLevel, host_aes: bool, host_pmull: bool) -> String {
    let mut flags = Vec::with_capacity(44);
    flags.extend_from_slice(&["fpu", "vme", "de", "pse", "tsc", "msr", "pae", "mce", "cx8"]);
    if !is_32bits {
        flags.push("sep");
    }
    flags.extend_from_slice(&[
        "mtrr", "pge", "mca", "cmov", "pat", "pse36", "clflush", "dts", "mmx", "fxsr", "sse",
        "sse2",
    ]);
    if !is_32bits {
        flags.push("syscall");
    }
    flags.extend_from_slice(&["nx", "rdtscp"]);
    if !is_32bits {
        flags.push("lm");
    }
    flags.extend_from_slice(&[
        "constant_tsc",
        "nonstop_tsc",
        "pni",
        "ssse3",
        "cx16",
        "sse4_1",
        "sse4_2",
        "movbe",
        "popcnt",
    ]);
    if host_pmull {
        flags.push("pclmulqdq");
    }
    if host_aes {
        flags.push("aes");
    }
    if matches!(avx, AvxLevel::Avx1 | AvxLevel::Avx2) {
        flags.extend_from_slice(&["xsave", "avx", "f16c", "xsaveopt"]);
    }
    if avx == AvxLevel::Avx2 {
        flags.extend_from_slice(&["fma", "avx2"]);
    }
    flags.extend_from_slice(&[
        "bmi1",
        "bmi2",
        "clflushopt",
        "sha_ni",
        "lahf_lm",
        "abm",
        "3dnowprefetch",
    ]);
    flags.join(" ")
}

/// 格式化完整的 `/proc/cpuinfo` 文本（与 `shim` Leaf 0/1/7/0xD/0x8000_0001..8 严格对齐）。
pub fn format_cpuinfo(spec: &CpuInfoSpec<'_>) -> String {
    let ncpu = spec.ncpu.max(1);
    let freq_mhz = spec.frequency_hz as f64 / 1_000_000.0;
    let bogomips = spec.bogomips_scaled as f64 / 1_000_000.0;
    let cpuid_level = spec.avx.cpuid_level();
    let flags = format_flags(spec.is_32bits, spec.avx, spec.host_aes, spec.host_pmull);
    let addr_bits = if spec.is_32bits { 32 } else { 48 };
    let mut out = String::with_capacity(ncpu as usize * 512);
    for core in 0..ncpu {
        let _ = writeln!(
            out,
            "processor\t: {core}\n\
             vendor_id\t: GenuineIntel\n\
             cpu family\t: 6\n\
             model\t\t: 69\n\
             model name\t: {}\n\
             stepping\t: 1\n\
             microcode\t: 0x10\n\
             cpu MHz\t\t: {freq_mhz:.2}\n\
             cache size\t: 4096 KB\n\
             physical id\t: 0\n\
             siblings\t: {ncpu}\n\
             core id\t\t: {core}\n\
             cpu cores\t: {ncpu}\n\
             apicid\t\t: {core}\n\
             initial apicid\t: {core}\n\
             fpu\t\t: yes\n\
             fpu_exception\t: yes\n\
             cpuid level\t: {cpuid_level}\n\
             wp\t\t: yes\n\
             flags\t\t: {flags}\n\
             bogomips\t: {bogomips:.2}\n\
             clflush size\t: 64\n\
             cache_alignment\t: 64\n\
             address sizes\t: {addr_bits} bits physical, {addr_bits} bits virtual\n\
             power management:\n",
            spec.model_name
        );
    }
    out
}

#[cfg(feature = "loader")]
pub fn write_to_fd(fd: i32) {
    // SAFETY: `getauxval(AT_HWCAP)` 仅读只读辅助向量；Box64 在执行 guest 前已完成全局初始化。
    let text = unsafe {
        let hwcap = libc::getauxval(libc::AT_HWCAP);
        let info = crate::ffi::sysinfo_ptr();
        let model_name = cstr_or_fallback(
            (*info).box64_cpuname.cast_const(),
            (*info).cpuname.cast_const(),
        );
        let ncpu = if (*info).box64_ncpu > 0 {
            (*info).box64_ncpu
        } else {
            (*info).ncpu.max(1)
        };
        format_cpuinfo(&CpuInfoSpec {
            ncpu,
            frequency_hz: (*info).frequency,
            bogomips_scaled: (*info).bogomips,
            model_name: &model_name,
            is_32bits: crate::ffi::is_32bits_mode(),
            avx: AvxLevel::from_env(crate::ffi::env_avx()),
            host_aes: hwcap & libc::HWCAP_AES != 0,
            host_pmull: hwcap & libc::HWCAP_PMULL != 0,
        })
    };
    write_all_fd(fd, text.as_bytes());
}

#[cfg(feature = "loader")]
unsafe fn cstr_or_fallback(
    primary: *const libc::c_char,
    secondary: *const libc::c_char,
) -> std::borrow::Cow<'static, str> {
    for ptr in [primary, secondary] {
        if !ptr.is_null() {
            // SAFETY: Box64 `sysinfo.c` 保证非空字符串以 NUL 结尾并在进程生命周期内有效。
            let text = unsafe { core::ffi::CStr::from_ptr(ptr) }.to_string_lossy();
            if !text.is_empty() {
                return std::borrow::Cow::Owned(text.into_owned());
            }
        }
    }
    std::borrow::Cow::Borrowed("Box64 on AArch64")
}

#[cfg(feature = "loader")]
fn write_all_fd(fd: i32, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        // SAFETY: `fd` 由 Box64 `wrappedlibc.c` 传入且在本次调用期间有效；`bytes` 指针与长度匹配。
        let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written > 0 {
            bytes = &bytes[written as usize..];
        } else if written < 0 {
            // SAFETY: 仅读取当前线程 `errno`。
            if unsafe { *libc::__errno_location() } == libc::EINTR {
                continue;
            }
            break;
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn flag_set(
        is_32bits: bool,
        avx: AvxLevel,
        host_aes: bool,
        host_pmull: bool,
    ) -> BTreeSet<String> {
        format_flags(is_32bits, avx, host_aes, host_pmull)
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn avx_env_maps_distinctly_to_shim_cpu_features() {
        assert_eq!(AvxLevel::from_env(0), AvxLevel::Disabled);
        assert_eq!(AvxLevel::from_env(1), AvxLevel::Avx1);
        assert_eq!(AvxLevel::from_env(2), AvxLevel::Avx2);
        assert_eq!(AvxLevel::Disabled.cpu_features(), EXECUTION_CPU_DISABLE_AVX);
        assert_eq!(AvxLevel::Avx1.cpu_features(), EXECUTION_CPU_DISABLE_AVX2);
        assert_eq!(AvxLevel::Avx2.cpu_features(), EXECUTION_CPU_DEFAULT);
    }

    #[test]
    fn flags_match_shim_cpuid_and_never_advertise_unimplemented_extensions() {
        for is_32bits in [false, true] {
            for avx in [AvxLevel::Disabled, AvxLevel::Avx1, AvxLevel::Avx2] {
                for (host_aes, host_pmull) in [(false, false), (true, false), (true, true)] {
                    let flags = flag_set(is_32bits, avx, host_aes, host_pmull);
                    for forbidden in ["adx", "vaes", "randr", "rdrand", "avx512f", "mpx"] {
                        assert!(
                            !flags.contains(forbidden),
                            "must never advertise {forbidden}"
                        );
                    }
                    assert_eq!(flags.contains("aes"), host_aes);
                    assert_eq!(flags.contains("pclmulqdq"), host_pmull);
                    assert_eq!(flags.contains("sep"), !is_32bits);
                    assert_eq!(flags.contains("syscall"), !is_32bits);
                    assert_eq!(flags.contains("lm"), !is_32bits);

                    let has_avx1 = avx != AvxLevel::Disabled;
                    let has_avx2 = avx == AvxLevel::Avx2;
                    for tok in ["avx", "xsave", "f16c", "xsaveopt"] {
                        assert_eq!(flags.contains(tok), has_avx1, "tok={tok} avx={avx:?}");
                    }
                    for tok in ["avx2", "fma"] {
                        assert_eq!(flags.contains(tok), has_avx2, "tok={tok} avx={avx:?}");
                    }
                    for base in ["sse2", "sse4_2", "bmi1", "bmi2", "clflushopt", "sha_ni"] {
                        assert!(flags.contains(base), "missing baseline {base}");
                    }
                }
            }
        }
    }

    #[test]
    fn format_cpuinfo_renders_matching_topology_cpuid_level_and_address_sizes() {
        let text64 = format_cpuinfo(&CpuInfoSpec {
            ncpu: 2,
            frequency_hz: 2_400_000_000,
            bogomips_scaled: 4_800_000_000,
            model_name: "Box64 on AArch64",
            is_32bits: false,
            avx: AvxLevel::Avx1,
            host_aes: true,
            host_pmull: false,
        });
        assert!(text64.contains("processor\t: 0\n"));
        assert!(text64.contains("processor\t: 1\n"));
        assert!(text64.contains("cpuid level\t: 13\n"));
        assert!(text64.contains("cpu MHz\t\t: 2400.00\n"));
        assert!(text64.contains("bogomips\t: 4800.00\n"));
        assert!(text64.contains("address sizes\t: 48 bits physical, 48 bits virtual\n"));

        let text32 = format_cpuinfo(&CpuInfoSpec {
            ncpu: 1,
            frequency_hz: 1_800_000_000,
            bogomips_scaled: 3_600_000_000,
            model_name: "Box32",
            is_32bits: true,
            avx: AvxLevel::Disabled,
            host_aes: false,
            host_pmull: false,
        });
        assert!(text32.contains("cpuid level\t: 7\n"));
        assert!(text32.contains("address sizes\t: 32 bits physical, 32 bits virtual\n"));
    }
}
