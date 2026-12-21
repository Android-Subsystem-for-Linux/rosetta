//! D5 向量快速路径回归：CVTSS2SD/CVTSD2SS、SQRT、MIN/MAX、HADD/HSUB/ADDSUB、转换与谓词。
use super::*;
use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::InstDecoder;

pub(super) fn compile(bytes: &[u8], target: Target) -> Artifact {
    Compiler::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap(), target).unwrap()
}

pub(super) fn disasm(words: &[u32]) -> Vec<String> {
    let decoder = InstDecoder::default();
    words
        .iter()
        .map(|&word| {
            let bytes = word.to_le_bytes();
            let mut reader = U8Reader::new(&bytes);
            decoder
                .decode(&mut reader)
                .unwrap_or_else(|error| panic!("invalid A64 word {word:#010x}: {error}"))
                .to_string()
        })
        .collect()
}

pub(super) fn has_mrs_msr(words: &[u32]) -> bool {
    words
        .iter()
        .any(|&word| matches!(word & 0xfff0_0000, 0xd530_0000 | 0xd510_0000))
}

#[test]
fn fast_scalar_convert_and_sqrt_eliminate_mxcsr_roundtrips() {
    let fast = x64_target();
    let precise_nan = fast.with_x64_fast_nan(false);
    let precise_round = fast.with_x64_fast_round(X64FastRound::Precise);

    // cvtss2sd xmm0, xmm1; ret -> 仅需 fast_nan，两指令 FCVT + INS（反汇编为 mov v0.d[0]）。
    let ss2sd = compile(&[0xf3, 0x0f, 0x5a, 0xc1, 0xc3], fast);
    let ss2sd_words = words_for_pc(&ss2sd, 0x1000);
    assert!(!has_mrs_msr(&ss2sd_words));
    let text = disasm(&ss2sd_words);
    assert_eq!(text.len(), 2, "{text:?}");
    assert!(text[0].starts_with("fcvt "), "{text:?}");
    assert!(text[1].starts_with("mov v0.d[0],"), "{text:?}");
    assert!(!has_mrs_msr(&words_for_pc(
        &compile(&[0xf3, 0x0f, 0x5a, 0xc1, 0xc3], precise_round),
        0x1000,
    )));
    assert!(
        words_for_pc(
            &compile(&[0xf3, 0x0f, 0x5a, 0xc1, 0xc3], precise_nan),
            0x1000
        )
        .len()
            > ss2sd_words.len() * 4
    );

    // cvtsd2ss xmm0, xmm1; ret -> 需要 fast_nan 且 fast_round。
    let sd2ss = compile(&[0xf2, 0x0f, 0x5a, 0xc1, 0xc3], fast);
    let sd2ss_words = words_for_pc(&sd2ss, 0x1000);
    assert!(!has_mrs_msr(&sd2ss_words));
    let text = disasm(&sd2ss_words);
    assert_eq!(text.len(), 2, "{text:?}");
    assert!(text[0].starts_with("fcvt "), "{text:?}");
    assert!(text[1].starts_with("mov v0.s[0],"), "{text:?}");
    assert!(has_mrs_msr(&words_for_pc(
        &compile(&[0xf2, 0x0f, 0x5a, 0xc1, 0xc3], precise_round),
        0x1000,
    )));

    // sqrtps/sqrtpd/sqrtss/sqrtsd/vsqrtps -> 直接 FSQRT，无 MRS/MSR。
    for (name, bytes, expected_len) in [
        ("sqrtps", &[0x0f, 0x51, 0xc1, 0xc3][..], Some(1)),
        ("sqrtpd", &[0x66, 0x0f, 0x51, 0xc1, 0xc3][..], Some(1)),
        ("sqrtss", &[0xf3, 0x0f, 0x51, 0xc1, 0xc3][..], Some(2)),
        ("sqrtsd", &[0xf2, 0x0f, 0x51, 0xc1, 0xc3][..], Some(2)),
        ("vsqrtps256", &[0xc5, 0xfc, 0x51, 0xc1, 0xc3][..], None),
    ] {
        let fast_words = words_for_pc(&compile(bytes, fast), 0x1000);
        assert!(!has_mrs_msr(&fast_words), "{name}: {fast_words:x?}");
        let text = disasm(&fast_words);
        assert!(
            text.iter().any(|line| line.starts_with("fsqrt ")),
            "{name}: {text:?}"
        );
        if let Some(len) = expected_len {
            assert_eq!(text.len(), len, "{name}: {text:?}");
        }
        assert!(
            has_mrs_msr(&words_for_pc(&compile(bytes, precise_nan), 0x1000)),
            "{name} should fall back under fast_nan=false"
        );
    }
}

#[test]
fn fast_packed_minmax_hadd_hsub_addsub_avoid_fmin_fmax() {
    let fast = x64_target();
    let precise_nan = fast.with_x64_fast_nan(false);

    for (name, bytes) in [
        ("minps", &[0x0f, 0x5d, 0xc1, 0xc3][..]),
        ("maxps", &[0x0f, 0x5f, 0xc1, 0xc3][..]),
        ("minpd", &[0x66, 0x0f, 0x5d, 0xc1, 0xc3][..]),
        ("maxpd", &[0x66, 0x0f, 0x5f, 0xc1, 0xc3][..]),
    ] {
        let words = words_for_pc(&compile(bytes, fast), 0x1000);
        assert!(!has_mrs_msr(&words), "{name}");
        let text = disasm(&words);
        assert!(
            text.iter().any(|l| l.starts_with("fcmgt ")),
            "{name}: {text:?}"
        );
        assert!(
            text.iter().any(|l| l.starts_with("bsl ")),
            "{name}: {text:?}"
        );
        assert!(
            !text
                .iter()
                .any(|l| l.starts_with("fmin") || l.starts_with("fmax")),
            "{name} must not emit A64 fmin/fmax: {text:?}"
        );
        let precise_words = words_for_pc(&compile(bytes, precise_nan), 0x1000);
        assert!(
            precise_words.len() > words.len() * 4,
            "{name} precise path should inspect SNaN lanes"
        );
    }

    for (name, bytes, required) in [
        (
            "haddps",
            &[0xf2, 0x0f, 0x7c, 0xc1, 0xc3][..],
            &["faddp "][..],
        ),
        (
            "haddpd",
            &[0x66, 0x0f, 0x7c, 0xc1, 0xc3][..],
            &["faddp "][..],
        ),
        (
            "vhsubps",
            &[0xc5, 0xf3, 0x7d, 0xd3, 0xc3][..],
            &["uzp1 ", "uzp2 ", "fsub "][..],
        ),
        (
            "vhsubpd",
            &[0xc5, 0xf1, 0x7d, 0xd3, 0xc3][..],
            &["uzp1 ", "uzp2 ", "fsub "][..],
        ),
        (
            "vaddsubps",
            &[0xc5, 0xf3, 0xd0, 0xd3, 0xc3][..],
            &["fsub ", "fadd ", "uzp1 ", "uzp2 ", "zip1 "][..],
        ),
        (
            "vaddsubpd",
            &[0xc5, 0xf1, 0xd0, 0xd3, 0xc3][..],
            &["fsub ", "fadd ", "mov v17.d[1],"][..],
        ),
    ] {
        let words = words_for_pc(&compile(bytes, fast), 0x1000);
        assert!(!has_mrs_msr(&words), "{name}");
        let text = disasm(&words);
        for prefix in required {
            assert!(
                text.iter().any(|line| line.starts_with(prefix)),
                "{name} missing {prefix}: {text:?}"
            );
        }
    }
}

#[test]
fn fast_packed_convert_and_to_integer_cover_all_forms_and_vex_checkpoints() {
    let fast = x64_target();

    for (name, bytes, required, wide) in [
        (
            "cvtdq2ps",
            &[0x0f, 0x5b, 0xc1, 0xc3][..],
            &["scvtf "][..],
            false,
        ),
        (
            "cvtps2pd",
            &[0x0f, 0x5a, 0xc1, 0xc3][..],
            &["fcvtl "][..],
            false,
        ),
        (
            "cvtdq2pd",
            &[0xf3, 0x0f, 0xe6, 0xc1, 0xc3][..],
            &["sshll ", "scvtf "][..],
            false,
        ),
        (
            "cvtpd2ps",
            &[0x66, 0x0f, 0x5a, 0xc1, 0xc3][..],
            &["fcvtn "][..],
            false,
        ),
        (
            "vcvtdq2ps256",
            &[0xc5, 0xfc, 0x5b, 0xc1, 0xc3][..],
            &["scvtf "][..],
            true,
        ),
        (
            "vcvtpd2ps256",
            &[0xc5, 0xfd, 0x5a, 0xc1, 0xc3][..],
            &["fcvtn "][..],
            true,
        ),
        (
            "cvtps2dq",
            &[0x66, 0x0f, 0x5b, 0xc1, 0xc3][..],
            &["frinti ", "fcvtzs ", "movi ", "fcmgt ", "bsl "][..],
            false,
        ),
        (
            "cvttps2dq",
            &[0xf3, 0x0f, 0x5b, 0xc1, 0xc3][..],
            &["fcvtzs ", "movi ", "fcmgt ", "bsl "][..],
            false,
        ),
        (
            "cvtpd2dq",
            &[0xf2, 0x0f, 0xe6, 0xc1, 0xc3][..],
            &[
                "frinti ", "fcvtzs ", "fcmeq ", "xtn ", "sshll ", "cmeq ", "bsl ",
            ][..],
            false,
        ),
        (
            "cvttpd2dq",
            &[0x66, 0x0f, 0xe6, 0xc1, 0xc3][..],
            &["fcvtzs ", "fcmeq ", "xtn ", "sshll ", "cmeq ", "bsl "][..],
            false,
        ),
        (
            "vcvtpd2dq256",
            &[0xc5, 0xff, 0xe6, 0xc1, 0xc3][..],
            &["frinti ", "bsl "][..],
            true,
        ),
    ] {
        let artifact = compile(bytes, fast);
        let words = words_for_pc(&artifact, 0x1000);
        assert!(!has_mrs_msr(&words), "{name}");
        let text = disasm(&words);
        for prefix in required {
            assert!(
                text.iter().any(|line| line.starts_with(prefix)),
                "{name} missing {prefix}: {text:?}"
            );
        }
        if name.contains("cvtt") {
            assert!(
                !text.iter().any(|line| line.starts_with("frinti ")),
                "{name}: {text:?}"
            );
        }
        if wide {
            // 快速路径 256 位不提交 MXCSR（commit_fp_status=false），不得写入 Frame::MXCSR。
            let str_mxcsr = 0xf900_0397 | ((crate::state::Frame::MXCSR / 8) << 10);
            assert!(
                !words.contains(&str_mxcsr),
                "{name} fast path must not touch Frame::MXCSR"
            );
        }
    }

    // 128 位 VEX：写完 v2 后立即切到 next_pc 且带 clear_vectors(1<<18)，清高半部前无半提交窗口。
    for (name, bytes) in [
        ("vcvtdq2ps128", &[0xc5, 0xf8, 0x5b, 0xd3, 0xc3][..]),
        ("vcvtpd2dq128", &[0xc5, 0xfb, 0xe6, 0xd3, 0xc3][..]),
        ("vsqrtps128", &[0xc5, 0xf8, 0x51, 0xd3, 0xc3][..]),
    ] {
        let artifact = compile(bytes, fast);
        let next = Pc::Guest(0x1000 + (bytes.len() - 1) as u64);
        assert!(
            artifact
                .state_points()
                .iter()
                .any(|point| point.pc == next && point.clear_vectors == (1 << 18)),
            "{name} missing 128-bit VEX clear_vectors checkpoint before upper zero store"
        );
    }
}

#[test]
fn fast_predicate_covers_all_32_controls_and_keeps_scalar_lanes_isolated() {
    let fast = x64_target();
    let precise_nan = fast.with_x64_fast_nan(false);

    for control in 0..32u8 {
        for (name, bytes, scalar) in [
            ("vcmpps", [0xc5, 0xf0, 0xc2, 0xd3, control, 0xc3], false),
            ("vcmppd", [0xc5, 0xf1, 0xc2, 0xd3, control, 0xc3], false),
            ("vcmpss", [0xc5, 0xf2, 0xc2, 0xd3, control, 0xc3], true),
            ("vcmpsd", [0xc5, 0xf3, 0xc2, 0xd3, control, 0xc3], true),
        ] {
            let words = words_for_pc(&compile(&bytes, fast), 0x1000);
            assert!(!has_mrs_msr(&words), "{name} control={control}");
            let text = disasm(&words);
            if scalar {
                // 标量谓词只发射标量 FCMEQ/FCMGT/FCMGE（s/d），绝不触碰上层 lane 污染 FPSR。
                assert!(
                    !text.iter().any(|line| {
                        (line.starts_with("fcmeq ")
                            || line.starts_with("fcmgt ")
                            || line.starts_with("fcmge "))
                            && (line.contains(".4s") || line.contains(".2d"))
                    }),
                    "{name} control={control} used packed compare: {text:?}"
                );
            }
        }
    }

    let fast_words = words_for_pc(
        &compile(&[0xc5, 0xf0, 0xc2, 0xd3, 0x01, 0xc3], fast),
        0x1000,
    );
    let precise_words = words_for_pc(
        &compile(&[0xc5, 0xf0, 0xc2, 0xd3, 0x01, 0xc3], precise_nan),
        0x1000,
    );
    assert!(precise_words.len() > fast_words.len() * 4);
}
