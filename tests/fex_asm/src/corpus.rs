//! FEX-Emu ASM 语料反序列化与 `x86-64-v3` 能力边界分类（禁止静默跳过任何未知特性）。
#![forbid(unsafe_code)]

use serde::Deserialize;
use shim::target::A64Features;
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(Debug, Deserialize)]
pub struct CorpusManifest {
    pub version: u32,
    pub cases: Vec<TestCase>,
}

#[derive(Debug, Deserialize)]
pub struct TestCase {
    pub name: String,
    pub is_64bit: bool,
    pub code_offset: usize,
    pub code_len: usize,
    pub disabled: bool,
    pub x87_reduced_precision: bool,
    pub host_features: Vec<String>,
    pub stack_size: u64,
    pub entry_point: u64,
    pub memory_regions: Vec<[u64; 2]>,
    pub memory_data: Vec<(u64, String)>,
    pub reg_data: BTreeMap<String, Vec<u64>>,
    pub env: BTreeMap<String, String>,
}

pub struct Corpus {
    pub cases: Vec<TestCase>,
    pub code_blob: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExclusionReason {
    UpstreamDisabled,
    X87ReducedPrecision,
    OutOfScopeFeature(String),
    HostHardwareLacks(String),
}

/// 严格属于 `x86-64-v3` + `shim` 承诺范围的 FEX `HostFeatures`。
const IN_SCOPE_V3_FEATURES: &[&str] = &[
    "SSSE3", "SSE4.1", "SSE4.2", "AVX", "BMI1", "BMI2", "XSAVE", "AES", "PCLMUL", "SHA", "MOVBE",
    "CLFLOPT", "LINUX",
];

/// 明确位于 `x86-64-v3` 之外的 FEX `HostFeatures`（严禁静默新增未登记项）。
const OUT_OF_SCOPE_FEATURES: &[&str] = &[
    "3DNOW",
    "SSE4A",
    "RAND",
    "CLZERO",
    "CLWB",
    "AES256",
    "AFP",
    "ADX",
    "RDPID",
    "FSGSBASE",
    "EMMI",
    "AVX_VNNI",
    "SERIALIZE",
    "AVX_NE_CONVERT",
    "AVX_VNNI_INT8",
    "AVX_VNNI_INT16",
    "AVX_IFMA",
    "SHA512",
];

impl Corpus {
    pub fn load(manifest_path: &Path, bin_path: &Path) -> io::Result<Self> {
        let raw_manifest = fs::read_to_string(manifest_path)?;
        let manifest: CorpusManifest = serde_json::from_str(&raw_manifest)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        if manifest.version != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported fex corpus version {}", manifest.version),
            ));
        }
        let code_blob = fs::read(bin_path)?;
        Ok(Self {
            cases: manifest.cases,
            code_blob,
        })
    }

    pub fn code_slice(&self, case: &TestCase) -> &[u8] {
        &self.code_blob[case.code_offset..case.code_offset + case.code_len]
    }
}

impl TestCase {
    /// 按上游禁用表、80 位 x87 精度语义与 `x86-64-v3` 能力表判断是否在门禁范围内。
    /// 遇到未登记的 FEX `HostFeatures` 直接 panic，杜绝静默跳过。
    pub fn exclusion_reason(&self, native: A64Features) -> Option<ExclusionReason> {
        if self.disabled {
            return Some(ExclusionReason::UpstreamDisabled);
        }
        if self.x87_reduced_precision {
            return Some(ExclusionReason::X87ReducedPrecision);
        }
        for feature in &self.host_features {
            let feat = feature.as_str();
            if OUT_OF_SCOPE_FEATURES.contains(&feat) {
                return Some(ExclusionReason::OutOfScopeFeature(feature.clone()));
            }
            if !IN_SCOPE_V3_FEATURES.contains(&feat) {
                panic!(
                    "unclassified FEX HostFeature '{feat}' in {}; update IN_SCOPE_V3_FEATURES or OUT_OF_SCOPE_FEATURES",
                    self.name
                );
            }
            if feat == "AES" && !native.aes() {
                return Some(ExclusionReason::HostHardwareLacks("AES".to_string()));
            }
            if feat == "PCLMUL" && !native.pmull() {
                return Some(ExclusionReason::HostHardwareLacks("PMULL".to_string()));
            }
        }
        None
    }

    pub fn decoded_memory_data(&self) -> io::Result<Vec<(u64, Vec<u8>)>> {
        let mut out = Vec::with_capacity(self.memory_data.len());
        for (addr, hex) in &self.memory_data {
            if !hex.len().is_multiple_of(2) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: odd hex length for {addr:#x}", self.name),
                ));
            }
            let mut bytes = Vec::with_capacity(hex.len() / 2);
            let (chunks, remainder) = hex.as_bytes().as_chunks::<2>();
            debug_assert!(remainder.is_empty());
            for chunk in chunks {
                let s = std::str::from_utf8(chunk)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
                let byte = u8::from_str_radix(s, 16)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
                bytes.push(byte);
            }
            out.push((*addr, bytes));
        }
        Ok(out)
    }
}
