//! FEX-Emu ASM 门禁失败分类与 `baseline_xfail.json` 严格类别校验。

use serde::Deserialize;
use std::{collections::BTreeMap, fmt};

/// 门禁失败的封闭分类枚举，防止基线用例从 `mismatch` 静默退化为 `fault`/`timeout` 等更高危故障。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FailureCategory {
    SetupError,
    RuntimeError,
    Timeout,
    TsoUnalignedLoop,
    RuntimeUnsupported,
    SmcError,
    Fault,
    CompileUnsupported,
    CompileError,
    FetchUnmapped,
    SourceError,
    ArenaError,
    DecodeUnsupported,
    DecodeInvalid,
    Mismatch,
}

impl FailureCategory {
    #[cfg(test)]
    const ALL: [Self; 15] = [
        Self::SetupError,
        Self::RuntimeError,
        Self::Timeout,
        Self::TsoUnalignedLoop,
        Self::RuntimeUnsupported,
        Self::SmcError,
        Self::Fault,
        Self::CompileUnsupported,
        Self::CompileError,
        Self::FetchUnmapped,
        Self::SourceError,
        Self::ArenaError,
        Self::DecodeUnsupported,
        Self::DecodeInvalid,
        Self::Mismatch,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SetupError => "setup_error",
            Self::RuntimeError => "runtime_error",
            Self::Timeout => "timeout",
            Self::TsoUnalignedLoop => "tso_unaligned_loop",
            Self::RuntimeUnsupported => "runtime_unsupported",
            Self::SmcError => "smc_error",
            Self::Fault => "fault",
            Self::CompileUnsupported => "compile_unsupported",
            Self::CompileError => "compile_error",
            Self::FetchUnmapped => "fetch_unmapped",
            Self::SourceError => "source_error",
            Self::ArenaError => "arena_error",
            Self::DecodeUnsupported => "decode_unsupported",
            Self::DecodeInvalid => "decode_invalid",
            Self::Mismatch => "mismatch",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "setup_error" => Some(Self::SetupError),
            "runtime_error" => Some(Self::RuntimeError),
            "timeout" => Some(Self::Timeout),
            "tso_unaligned_loop" => Some(Self::TsoUnalignedLoop),
            "runtime_unsupported" => Some(Self::RuntimeUnsupported),
            "smc_error" => Some(Self::SmcError),
            "fault" => Some(Self::Fault),
            "compile_unsupported" => Some(Self::CompileUnsupported),
            "compile_error" => Some(Self::CompileError),
            "fetch_unmapped" => Some(Self::FetchUnmapped),
            "source_error" => Some(Self::SourceError),
            "arena_error" => Some(Self::ArenaError),
            "decode_unsupported" => Some(Self::DecodeUnsupported),
            "decode_invalid" => Some(Self::DecodeInvalid),
            "mismatch" => Some(Self::Mismatch),
            _ => None,
        }
    }
}

impl fmt::Display for FailureCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XfailMatch {
    Expected,
    CategoryDrift { expected: FailureCategory },
    Unexpected,
}

#[derive(Debug, Default, Deserialize)]
struct XfailFile {
    #[serde(default)]
    xfail: BTreeMap<String, String>,
}

/// 解析单条 `"<category>: <detail>"` 基线条目。
pub fn parse_xfail_entry(value: &str) -> Result<FailureCategory, String> {
    let Some((prefix, _)) = value.split_once(": ") else {
        return Err(format!(
            "missing '<category>: <detail>' separator in '{value}'"
        ));
    };
    FailureCategory::parse(prefix)
        .ok_or_else(|| format!("unknown failure category '{prefix}' in '{value}'"))
}

/// 解析并校验完整 `baseline_xfail.json` 文本；非法 JSON 或未知类别直接返回错误列表。
pub fn parse_xfail_manifest(text: &str) -> Result<BTreeMap<String, FailureCategory>, Vec<String>> {
    let parsed: XfailFile =
        serde_json::from_str(text).map_err(|err| vec![format!("invalid xfail json: {err}")])?;
    let mut out = BTreeMap::new();
    let mut errors = Vec::new();
    for (name, value) in parsed.xfail {
        match parse_xfail_entry(&value) {
            Ok(category) => {
                out.insert(name, category);
            }
            Err(err) => errors.push(format!("{name}: {err}")),
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// 按用例名与失败类别同时核对基线预期。
pub fn match_failure(
    xfail_map: &BTreeMap<String, FailureCategory>,
    case_name: &str,
    actual: FailureCategory,
) -> XfailMatch {
    match xfail_map.get(case_name) {
        Some(&expected) if expected == actual => XfailMatch::Expected,
        Some(&expected) => XfailMatch::CategoryDrift { expected },
        None => XfailMatch::Unexpected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_failure_categories_roundtrip() {
        for category in FailureCategory::ALL {
            assert_eq!(FailureCategory::parse(category.as_str()), Some(category));
        }
        assert_eq!(FailureCategory::parse("unknown_cat"), None);
    }

    #[test]
    fn parse_xfail_manifest_rejects_malformed_and_unknown_categories() {
        let malformed = r#"{"xfail":{"a.asm":"mismatch without colon","b.asm":"bogus: detail"}}"#;
        let errs = parse_xfail_manifest(malformed).unwrap_err();
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("a.asm"));
        assert!(errs[1].contains("b.asm"));
    }

    #[test]
    fn match_failure_detects_expected_unexpected_and_category_drift() {
        let manifest = r#"{"xfail":{"a.asm":"mismatch: XMM0 diff","b.asm":"decode_unsupported: opcode: FBLD"}}"#;
        let map = parse_xfail_manifest(manifest).unwrap();
        assert_eq!(
            match_failure(&map, "a.asm", FailureCategory::Mismatch),
            XfailMatch::Expected
        );
        assert_eq!(
            match_failure(&map, "a.asm", FailureCategory::Fault),
            XfailMatch::CategoryDrift {
                expected: FailureCategory::Mismatch,
            }
        );
        assert_eq!(
            match_failure(&map, "a.asm", FailureCategory::Timeout),
            XfailMatch::CategoryDrift {
                expected: FailureCategory::Mismatch,
            }
        );
        assert_eq!(
            match_failure(&map, "c.asm", FailureCategory::Fault),
            XfailMatch::Unexpected
        );
    }

    #[test]
    fn baseline_xfail_json_entries_have_valid_categories() {
        let map = parse_xfail_manifest(include_str!("../baseline_xfail.json"))
            .expect("baseline_xfail.json must only contain valid '<category>: <detail>' entries");
        assert!(!map.is_empty());
        assert!(!map.contains_key("ASM/OpSize/66_F7.asm"));
        assert!(!map.contains_key("ASM/VEX/vmaskmovdqu.asm"));
    }
}
