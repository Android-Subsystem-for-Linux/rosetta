//! 离线宿主工具：从真实 A64 与 x64 ELF 二进制采集代表性 `CachedPackage` 样本并训练
//! 单一 64 KiB 统一 Zstd 字典，输出 `runtime/executor/rust/src/runtime/cache/dict.zstd`。
#![forbid(unsafe_code)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use asl_zstd::{CDict, DDict, compress_with_dict, decompress_with_dict, train_dictionary};
use clap::{Arg, ArgAction, Command, value_parser};
use goblin::elf::{
    Elf,
    header::{EM_386, EM_AARCH64, EM_X86_64},
    program_header::{PF_X, PT_LOAD},
};
use shim::{
    backend::Compiler,
    frontend::{Block, Scan},
    source::{Isa, Source},
    target::{A64Features, Target, X64AddressWidth},
};

const PIE_BASE: u64 = 0x0000_5510_0000_0000;
const PIE_BASE_32: u64 = 0x5655_0000;
const MIN_INSTRUCTIONS: usize = 3;
const SCAN_WINDOW: usize = 4096;

struct Args {
    a64: Vec<PathBuf>,
    x64: Vec<PathBuf>,
    per_isa: usize,
    dict_bytes: usize,
    out: PathBuf,
}

fn parse_args() -> Args {
    let matches = Command::new("shim-cache-dict")
        .arg(
            Arg::new("a64")
                .long("a64")
                .required(true)
                .action(ArgAction::Append)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("x64")
                .long("x64")
                .required(true)
                .action(ArgAction::Append)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("per-isa")
                .long("per-isa")
                .default_value("2000")
                .value_parser(value_parser!(usize)),
        )
        .arg(
            Arg::new("dict-bytes")
                .long("dict-bytes")
                .default_value("65536")
                .value_parser(value_parser!(usize)),
        )
        .arg(
            Arg::new("out")
                .long("out")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .get_matches();

    Args {
        a64: matches
            .get_many::<PathBuf>("a64")
            .expect("required --a64")
            .cloned()
            .collect(),
        x64: matches
            .get_many::<PathBuf>("x64")
            .expect("required --x64")
            .cloned()
            .collect(),
        per_isa: *matches
            .get_one::<usize>("per-isa")
            .expect("default per-isa"),
        dict_bytes: *matches
            .get_one::<usize>("dict-bytes")
            .expect("default dict-bytes"),
        out: matches
            .get_one::<PathBuf>("out")
            .expect("required --out")
            .clone(),
    }
}

/// 提取 ELF32/ELF64 的全部可执行 `PT_LOAD` 段 `(vaddr, slice)`。
fn exec_segments(bytes: &[u8], expected_isa: Isa) -> Result<Vec<(u64, &[u8])>, String> {
    let elf = Elf::parse(bytes).map_err(|err| format!("parse ELF: {err}"))?;
    let expect_64 = expected_isa != Isa::X86;
    if elf.is_64 != expect_64 || !elf.little_endian {
        return Err(format!(
            "unexpected ELF class/endianness for {expected_isa:?}: is_64={} le={}",
            elf.is_64, elf.little_endian
        ));
    }
    let expected_machine = match expected_isa {
        Isa::A64 => EM_AARCH64,
        Isa::X64 => EM_X86_64,
        Isa::X86 => EM_386,
    };
    if elf.header.e_machine != expected_machine {
        return Err(format!(
            "ELF machine mismatch: got {}, expected {expected_machine}",
            elf.header.e_machine
        ));
    }
    let mut segments = Vec::new();
    for ph in &elf.program_headers {
        if ph.p_type != PT_LOAD || ph.p_flags & PF_X == 0 {
            continue;
        }
        let offset = usize::try_from(ph.p_offset).map_err(|_| "p_offset overflow")?;
        let filesz = usize::try_from(ph.p_filesz).map_err(|_| "p_filesz overflow")?;
        let end = offset
            .checked_add(filesz)
            .ok_or("segment overflow")?
            .min(bytes.len());
        if offset < end {
            segments.push((ph.p_vaddr, &bytes[offset..end]));
        }
    }
    if segments.is_empty() {
        return Err("no executable PT_LOAD segments".into());
    }
    Ok(segments)
}

fn targets() -> [Target; 2] {
    let base = A64Features::new(false, false);
    let mobile = A64Features::new(true, false).with_crc(true);
    [
        Target::new(base, base)
            .expect("base target")
            .with_x64_address_width(X64AddressWidth::Bits48),
        Target::new(mobile, base)
            .expect("mobile target")
            .with_x64_address_width(X64AddressWidth::Bits48),
    ]
}

fn collect_elf_samples(
    path: &Path,
    isa: Isa,
    quota: usize,
    out: &mut Vec<Vec<u8>>,
) -> Result<(), String> {
    let file = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let segments = exec_segments(&file, isa).map_err(|e| format!("{}: {e}", path.display()))?;
    let total_bytes: usize = segments.iter().map(|(_, s)| s.len()).sum();
    if total_bytes == 0 {
        return Ok(());
    }
    let align = if isa == Isa::A64 { 4usize } else { 1usize };
    // 按步长均匀覆盖整个代码段，避免只采到文件头部极少数函数。
    let stride = (total_bytes / quota.saturating_mul(2).max(1))
        .max(64)
        .next_multiple_of(align);
    let targets = targets();
    let start_count = out.len();

    'outer: for (vaddr, seg) in segments {
        let mut offset = 0usize;
        while offset + 32 <= seg.len() {
            let end = (offset + SCAN_WINDOW).min(seg.len());
            let slice_len = (end - offset) & !(align - 1);
            if slice_len < 32 {
                break;
            }
            let base = if isa == Isa::X86 {
                PIE_BASE_32
            } else {
                PIE_BASE
            };
            let mut pc =
                base.wrapping_add(vaddr).wrapping_add(offset as u64) & !((align as u64) - 1);
            if isa == Isa::X86 {
                pc = u64::from(pc as u32);
            }
            let target = targets[out.len() % targets.len()];
            let Ok(source) = Source::new(isa, pc, &seg[offset..offset + slice_len]) else {
                offset += stride;
                continue;
            };
            if let Ok(Scan::Complete(block)) = Block::scan(pc, source, target.guest_a64())
                && block.instructions().len() >= MIN_INSTRUCTIONS
                && let Ok(artifact) = Compiler::compile_block(block, target)
                && let Some(bytes) = artifact.encode_cached_package()
            {
                out.push(bytes);
                if out.len() - start_count >= quota {
                    break 'outer;
                }
            }
            offset += stride;
        }
    }
    eprintln!(
        "collected {:4} {:?} samples from {}",
        out.len() - start_count,
        isa,
        path.display()
    );
    Ok(())
}

fn evaluate(label: &str, cdict: &CDict, ddict: &DDict, samples: &[Vec<u8>]) -> Result<(), String> {
    let mut raw_total = 0usize;
    let mut comp_total = 0usize;
    let mut raw_fallback = 0usize;
    for sample in samples {
        raw_total += sample.len();
        let compressed = compress_with_dict(cdict, sample).map_err(|e| format!("compress: {e}"))?;
        let restored = decompress_with_dict(ddict, &compressed, sample.len())
            .map_err(|e| format!("decompress: {e}"))?;
        if restored != *sample {
            return Err(format!("{label}: round-trip mismatch"));
        }
        if sample.len() >= 128 && 4 + compressed.len() < sample.len() {
            comp_total += 21 + compressed.len();
        } else {
            raw_fallback += 1;
            comp_total += 17 + sample.len();
        }
    }
    let avg_raw = raw_total as f64 / samples.len().max(1) as f64;
    let avg_comp = comp_total as f64 / samples.len().max(1) as f64;
    let ratio = 100.0 * comp_total as f64 / raw_total.max(1) as f64;
    eprintln!(
        "{label}: n={} raw_avg={avg_raw:.1}B shc3_avg={avg_comp:.1}B ratio={ratio:.2}% raw_fallback={raw_fallback}",
        samples.len()
    );
    Ok(())
}

fn run() -> Result<(), String> {
    let args = parse_args();
    let mut a64_samples = Vec::new();
    let per_a64 = (args.per_isa / args.a64.len()).max(1);
    for path in &args.a64 {
        collect_elf_samples(path, Isa::A64, per_a64, &mut a64_samples)?;
    }
    let mut x64_samples = Vec::new();
    let per_x64 = (args.per_isa / args.x64.len()).max(1);
    for path in &args.x64 {
        collect_elf_samples(path, Isa::X64, per_x64, &mut x64_samples)?;
    }
    if a64_samples.len() < 100 || x64_samples.len() < 100 {
        return Err(format!(
            "insufficient samples: a64={} x64={}",
            a64_samples.len(),
            x64_samples.len()
        ));
    }

    // 80/20 切分：评估未见验证集压缩率，最终写入用全量样本训练。
    let a64_split = a64_samples.len() * 4 / 5;
    let x64_split = x64_samples.len() * 4 / 5;
    let eval_train: Vec<&[u8]> = a64_samples[..a64_split]
        .iter()
        .chain(x64_samples[..x64_split].iter())
        .map(Vec::as_slice)
        .collect();
    let eval_dict = train_dictionary(&eval_train, args.dict_bytes)
        .map_err(|e| format!("train eval dict: {e}"))?;
    let eval_cdict = CDict::new(&eval_dict, 3).map_err(|e| format!("cdict: {e}"))?;
    let eval_ddict = DDict::new(&eval_dict).map_err(|e| format!("ddict: {e}"))?;
    evaluate(
        "A64 holdout (20%)",
        &eval_cdict,
        &eval_ddict,
        &a64_samples[a64_split..],
    )?;
    evaluate(
        "x64 holdout (20%)",
        &eval_cdict,
        &eval_ddict,
        &x64_samples[x64_split..],
    )?;

    let all_samples: Vec<&[u8]> = a64_samples
        .iter()
        .chain(x64_samples.iter())
        .map(Vec::as_slice)
        .collect();
    let dict =
        train_dictionary(&all_samples, args.dict_bytes).map_err(|e| format!("train dict: {e}"))?;
    let cdict = CDict::new(&dict, 3).map_err(|e| format!("cdict: {e}"))?;
    let ddict = DDict::new(&dict).map_err(|e| format!("ddict: {e}"))?;
    evaluate("A64 full", &cdict, &ddict, &a64_samples)?;
    evaluate("x64 full", &cdict, &ddict, &x64_samples)?;

    if let Some(parent) = args.out.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(&args.out, &dict).map_err(|e| format!("write {}: {e}", args.out.display()))?;
    eprintln!(
        "wrote {} ({} bytes dict from {} A64 + {} x64 samples)",
        args.out.display(),
        dict.len(),
        a64_samples.len(),
        x64_samples.len()
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
