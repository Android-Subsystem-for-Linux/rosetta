use super::*;

#[test]
fn default_config_uses_zero_optimal_modes_and_validates() {
    let config = ExecutionConfig::default();
    assert_eq!(config.validate(), Ok(()));
    assert_eq!(config.nan_mode(), Ok(ExecutionNanMode::Native));
    assert_eq!(config.round_mode(), Ok(ExecutionRoundMode::Native));
    assert_eq!(config.tso_mode(), Ok(ExecutionTsoMode::Relaxed));
    assert_eq!(config.flags, 0);
    assert_eq!(config._pad, 0);
    assert_eq!(config.cpu_features, EXECUTION_CPU_DEFAULT);
}

#[test]
fn validate_requires_page_aligned_bridge_cache() {
    let mut config = ExecutionConfig {
        bridge_cache: EXECUTION_BRIDGE_CACHE_ALIGN as u64,
        ..ExecutionConfig::default()
    };
    assert_eq!(config.validate(), Ok(()));

    for misaligned in [8, 4096, (EXECUTION_BRIDGE_CACHE_ALIGN as u64) + 8] {
        config.bridge_cache = misaligned;
        assert!(
            matches!(
                config.validate(),
                Err(ConfigError::InvalidHeader { bridge_cache, .. }) if bridge_cache == misaligned
            ),
            "bridge_cache={misaligned:#x} must be rejected"
        );
    }

    config.bridge_cache = u64::MAX - (EXECUTION_BRIDGE_CACHE_ALIGN as u64) + 1;
    assert!(matches!(
        config.validate(),
        Err(ConfigError::InvalidHeader { .. })
    ));
}

#[test]
fn validate_accepts_x64_and_x86_isa_bitmask() {
    for isa in [
        EXECUTION_ISA_X64,
        EXECUTION_ISA_X86,
        EXECUTION_ISA_X64 | EXECUTION_ISA_X86,
    ] {
        let config = ExecutionConfig {
            isa,
            ..ExecutionConfig::default()
        };
        assert_eq!(config.validate(), Ok(()), "isa={isa:#x}");
    }
    for invalid in [0, 1 << 2, EXECUTION_ISA_MASK | (1 << 2), u32::MAX] {
        let config = ExecutionConfig {
            isa: invalid,
            ..ExecutionConfig::default()
        };
        assert!(
            matches!(
                config.validate(),
                Err(ConfigError::InvalidHeader { isa, .. }) if isa == invalid
            ),
            "invalid isa={invalid:#x} must be rejected"
        );
    }
}

#[test]
fn validate_checks_v2_header_fields() {
    let config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        tso_mode: ExecutionTsoMode::Full as u8,
        cpu_features: EXECUTION_CPU_DISABLE_AVX,
        ..ExecutionConfig::default()
    };
    assert_eq!(config.validate(), Ok(()));

    // 未知 flags、_pad、tso_mode、cpu_features 一律拒绝。
    let bad_flags = ExecutionConfig { flags: 1, ..config };
    assert!(matches!(
        bad_flags.validate(),
        Err(ConfigError::InvalidHeader { flags: 1, .. })
    ));

    let bad_pad = ExecutionConfig { _pad: 1, ..config };
    assert!(matches!(
        bad_pad.validate(),
        Err(ConfigError::InvalidHeader { pad: 1, .. })
    ));

    let bad_tso = ExecutionConfig {
        tso_mode: EXECUTION_TSO_MODES,
        ..config
    };
    assert!(matches!(
        bad_tso.validate(),
        Err(ConfigError::InvalidHeader {
            tso_mode: EXECUTION_TSO_MODES,
            ..
        })
    ));

    let avx1_only = ExecutionConfig {
        cpu_features: EXECUTION_CPU_DISABLE_AVX2,
        ..config
    };
    assert_eq!(avx1_only.validate(), Ok(()));

    let bad_cpu = ExecutionConfig {
        cpu_features: 1 << 2,
        ..config
    };
    assert!(matches!(
        bad_cpu.validate(),
        Err(ConfigError::InvalidHeader {
            cpu_features: 4,
            ..
        })
    ));
}

#[test]
fn validate_checks_bitmap_mutual_exclusions_and_va_limit() {
    let mut config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        ..ExecutionConfig::default()
    };
    // native_code_va_limit 非零须 4 KiB 对齐且要求 native_code_bitmap != 0。
    let orphan_limit = ExecutionConfig {
        native_code_va_limit: 0x1_0000,
        ..config
    };
    assert!(matches!(
        orphan_limit.validate(),
        Err(ConfigError::InvalidHeader { .. })
    ));

    config.native_code_bitmap = EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64;
    config.native_code_va_limit = 0x1_0000;
    assert_eq!(config.validate(), Ok(()));

    let misaligned_limit = ExecutionConfig {
        native_code_va_limit: 0x1_0001,
        ..config
    };
    assert!(matches!(
        misaligned_limit.validate(),
        Err(ConfigError::InvalidHeader { .. })
    ));

    // native_code_bitmap 与 bridge_cache / syscall_map 严格互斥。
    let both_bridge_and_bitmap = ExecutionConfig {
        bridge_cache: EXECUTION_BRIDGE_CACHE_ALIGN as u64,
        ..config
    };
    assert!(matches!(
        both_bridge_and_bitmap.validate(),
        Err(ConfigError::InvalidHeader { .. })
    ));

    let mut both_syscall_and_bitmap = config;
    both_syscall_and_bitmap.syscall_map[39] = ExecutionConfig::encode_syscall(172);
    assert_eq!(
        both_syscall_and_bitmap.validate(),
        Err(ConfigError::SyscallMapWithBitmap {
            index: 39,
            entry: 173,
        })
    );
}

#[test]
fn validate_checks_native_code_bitmap_alignment_isa_and_overflow() {
    let mut config = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        native_code_bitmap: EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64,
        ..ExecutionConfig::default()
    };
    assert_eq!(config.validate(), Ok(()));

    for misaligned in [1, 8, 2048, (EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64) + 1] {
        config.native_code_bitmap = misaligned;
        assert!(matches!(
            config.validate(),
            Err(ConfigError::InvalidHeader { native_code_bitmap, .. }) if native_code_bitmap == misaligned
        ));
    }

    config.native_code_bitmap = u64::MAX - (EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64) + 1;
    assert!(matches!(
        config.validate(),
        Err(ConfigError::InvalidHeader { .. })
    ));

    config.isa = EXECUTION_ISA_X86;
    config.native_code_bitmap = EXECUTION_NATIVE_CODE_BITMAP_ALIGN as u64;
    assert!(matches!(
        config.validate(),
        Err(ConfigError::InvalidHeader { isa, .. }) if isa == EXECUTION_ISA_X86
    ));
}

#[test]
fn segment_load_detail_round_trips_all_fields() {
    for (segment, selector, length, pop_bytes) in [
        (EXECUTION_SEG_SS, 0x0000, 3, 0),
        (EXECUTION_SEG_SS, 0x0023, 4, 0),
        (EXECUTION_SEG_SS, 0x002b, 1, 4),
        (EXECUTION_SEG_SS, 0x002b, 2, 2),
        (EXECUTION_SEG_FS, 0x0053, 2, 8),
        (EXECUTION_SEG_GS, 0xffff, 15, 0),
    ] {
        let encoded = encode_segment_load(segment, selector, length, pop_bytes);
        assert_eq!(
            decode_segment_load(encoded),
            ExecutionSegmentLoad {
                segment,
                selector,
                length,
                pop_bytes,
            }
        );
    }
}
