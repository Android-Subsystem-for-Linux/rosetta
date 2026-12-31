//! FEX-Emu `unittests/ASM` + `32Bit_ASM` 位精确对标门禁（实现 Bazel 分片协议与双向基线棘轮）。

mod corpus;
mod guest_mem;
mod runner;
mod xfail;

use corpus::{Corpus, ExclusionReason};
use runner::{CaseOutcome, Runner};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
};
use xfail::{FailureCategory, XfailMatch, match_failure, parse_xfail_manifest};

struct Cli {
    manifest: PathBuf,
    bin: PathBuf,
    xfail: Option<PathBuf>,
    filter: Option<String>,
    report: bool,
}

fn parse_args() -> Result<Cli, String> {
    let mut args = env::args().skip(1);
    let mut manifest = None;
    let mut bin = None;
    let mut xfail = None;
    let mut filter = None;
    let mut report = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--manifest" => manifest = args.next().map(PathBuf::from),
            "--bin" => bin = args.next().map(PathBuf::from),
            "--xfail" => xfail = args.next().map(PathBuf::from),
            "--filter" => filter = args.next(),
            "--report" => report = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Cli {
        manifest: resolve_runfile(manifest.ok_or("missing --manifest")?),
        bin: resolve_runfile(bin.ok_or("missing --bin")?),
        xfail: xfail.map(resolve_runfile),
        filter,
        report,
    })
}

fn resolve_runfile(path: PathBuf) -> PathBuf {
    if path.is_absolute() || path.exists() {
        return path;
    }
    if let Ok(root) = env::var("TEST_SRCDIR").or_else(|_| env::var("RUNFILES_DIR")) {
        let candidate = Path::new(&root).join("_main").join(&path);
        if candidate.exists() {
            return candidate;
        }
        let direct = Path::new(&root).join(&path);
        if direct.exists() {
            return direct;
        }
    }
    path
}

fn init_bazel_sharding() -> (usize, usize) {
    if let Ok(status_file) = env::var("TEST_SHARD_STATUS_FILE")
        && !status_file.is_empty()
    {
        fs::write(&status_file, b"").expect("touch TEST_SHARD_STATUS_FILE");
    }
    let total = env::var("TEST_TOTAL_SHARDS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let index = env::var("TEST_SHARD_INDEX")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    assert!(
        index < total,
        "invalid Bazel shard index {index} >= {total}"
    );
    (index, total)
}

fn load_xfail(path: Option<&Path>) -> Result<BTreeMap<String, FailureCategory>, Vec<String>> {
    let Some(path) = path else {
        return Ok(BTreeMap::new());
    };
    let text = fs::read_to_string(path).map_err(|err| {
        vec![format!(
            "failed to read xfail manifest {}: {err}",
            path.display()
        )]
    })?;
    parse_xfail_manifest(&text)
}

#[derive(Default)]
struct ShardSummary {
    excluded: BTreeMap<ExclusionReason, usize>,
    passed: usize,
    expected_fail: usize,
    unexpected_fail: Vec<(String, FailureCategory, String)>,
    unexpected_pass: Vec<String>,
    report_failures: BTreeMap<String, (FailureCategory, String)>,
}

fn validate_xfail_keys(corpus: &Corpus, xfail_map: &BTreeMap<String, FailureCategory>) -> bool {
    let known: std::collections::HashSet<&str> =
        corpus.cases.iter().map(|c| c.name.as_str()).collect();
    let unknown: Vec<&String> = xfail_map
        .keys()
        .filter(|name| !known.contains(name.as_str()))
        .collect();
    if unknown.is_empty() {
        return true;
    }
    eprintln!(
        "ERROR: {} unknown case(s) in baseline_xfail.json: {:?}",
        unknown.len(),
        &unknown[..unknown.len().min(10)]
    );
    false
}

fn execute_shard(
    corpus: &Corpus,
    runner: &mut Runner,
    cli: &Cli,
    xfail_map: &BTreeMap<String, FailureCategory>,
    shard_index: usize,
    total_shards: usize,
) -> ShardSummary {
    let native = runner.native_features();
    let mut summary = ShardSummary::default();
    for (idx, case) in corpus.cases.iter().enumerate() {
        if idx % total_shards != shard_index {
            continue;
        }
        if let Some(ref flt) = cli.filter
            && !case.name.contains(flt.as_str())
        {
            continue;
        }
        if let Some(reason) = case.exclusion_reason(native) {
            *summary.excluded.entry(reason).or_default() += 1;
            continue;
        }
        let code = corpus.code_slice(case);
        match runner.run_case(case, code) {
            CaseOutcome::Pass => {
                summary.passed += 1;
                if xfail_map.contains_key(&case.name) {
                    summary.unexpected_pass.push(case.name.clone());
                }
            }
            CaseOutcome::Fail { category, detail } => {
                if cli.report {
                    summary
                        .report_failures
                        .insert(case.name.clone(), (category, detail));
                } else {
                    match match_failure(xfail_map, &case.name, category) {
                        XfailMatch::Expected => summary.expected_fail += 1,
                        XfailMatch::CategoryDrift { expected } => summary.unexpected_fail.push((
                            case.name.clone(),
                            category,
                            format!(
                                "xfail category drift (expected '{expected}', got '{category}'): {detail}"
                            ),
                        )),
                        XfailMatch::Unexpected => {
                            summary.unexpected_fail.push((case.name.clone(), category, detail));
                        }
                    }
                }
            }
        }
    }
    summary
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(msg) => {
            eprintln!("fex_asm_harness: {msg}");
            return ExitCode::from(2);
        }
    };
    let (shard_index, total_shards) = init_bazel_sharding();
    let corpus = Corpus::load(&cli.manifest, &cli.bin).expect("load fex corpus");
    let xfail_map = match load_xfail(cli.xfail.as_deref()) {
        Ok(map) => map,
        Err(errors) => {
            eprintln!(
                "ERROR: invalid baseline_xfail.json ({} issue(s)):",
                errors.len()
            );
            for err in errors.iter().take(20) {
                eprintln!("  {err}");
            }
            return ExitCode::FAILURE;
        }
    };
    if !validate_xfail_keys(&corpus, &xfail_map) {
        return ExitCode::FAILURE;
    }
    let mut runner = Runner::new().expect("init shim runner");
    let native = runner.native_features();
    let summary = execute_shard(
        &corpus,
        &mut runner,
        &cli,
        &xfail_map,
        shard_index,
        total_shards,
    );
    report_summary(&summary, shard_index, total_shards, native, cli.report)
}

fn report_summary(
    summary: &ShardSummary,
    shard_index: usize,
    total_shards: usize,
    native: shim::target::A64Features,
    report: bool,
) -> ExitCode {
    let executed = summary.passed
        + summary.expected_fail
        + summary.unexpected_fail.len()
        + summary.report_failures.len();
    println!(
        "fex_asm shard {shard_index}/{total_shards}: executed={executed} passed={} \
         xfail={} unexpected_fail={} unexpected_pass={} excluded={} \
         (host_aes={} host_pmull={} host_crc={} host_lrcpc={}/{}/{})",
        summary.passed,
        summary.expected_fail,
        summary.unexpected_fail.len(),
        summary.unexpected_pass.len(),
        summary.excluded.values().sum::<usize>(),
        native.aes(),
        native.pmull(),
        native.crc(),
        native.lrcpc(),
        native.lrcpc2(),
        native.lrcpc3(),
    );
    for (reason, count) in &summary.excluded {
        println!("  excluded[{reason:?}]: {count}");
    }

    if report {
        print_report(&summary.report_failures);
        return ExitCode::SUCCESS;
    }
    if !summary.unexpected_fail.is_empty() {
        eprintln!("\nUNEXPECTED FAILURES ({}):", summary.unexpected_fail.len());
        for (name, cat, detail) in summary.unexpected_fail.iter().take(40) {
            eprintln!("  [{cat}] {name}: {detail}");
        }
    }
    if !summary.unexpected_pass.is_empty() {
        eprintln!(
            "\nUNEXPECTED PASSES / STALE XFAIL ({}): remove these from baseline_xfail.json:",
            summary.unexpected_pass.len()
        );
        for name in summary.unexpected_pass.iter().take(40) {
            eprintln!("  [xpass] {name}");
        }
    }
    if summary.unexpected_fail.is_empty() && summary.unexpected_pass.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn summarize_detail(detail: &str) -> String {
    if let Some(pos) = detail.find("opcode:") {
        let prefix = detail.split(':').next().unwrap_or("");
        let rest = &detail[pos..];
        let opcode = rest.split([',', '}']).next().unwrap_or(rest).trim();
        return format!("{prefix}: {opcode}");
    }
    detail.chars().take(120).collect()
}

fn print_report(failures: &BTreeMap<String, (FailureCategory, String)>) {
    let mut by_cat: BTreeMap<&str, usize> = BTreeMap::new();
    for (cat, _) in failures.values() {
        *by_cat.entry(cat.as_str()).or_default() += 1;
    }
    println!("REPORT_FAILURE_COUNTS: {by_cat:?}");
    println!("REPORT_XFAIL_JSON_BEGIN");
    println!("{{");
    println!("  \"xfail\": {{");
    let total = failures.len();
    for (i, (name, (cat, detail))) in failures.iter().enumerate() {
        let comma = if i + 1 < total { "," } else { "" };
        let short = summarize_detail(detail);
        let val = format!("{cat}: {short}");
        let k_json = serde_json::to_string(name).expect("json key");
        let v_json = serde_json::to_string(&val).expect("json val");
        println!("    {k_json}: {v_json}{comma}");
    }
    println!("  }}");
    println!("}}");
    println!("REPORT_XFAIL_JSON_END");
}
