//! 原16输入经真实公开Executor、State::run与source/native guards的配对计时。
//! 每输入一个新进程，服从每进程一次Attach；不复位产品ATTACHED。
mod case;
mod kernels;
mod report;

use super::*;
use crate::runtime::tests::scheduling;
use case::Case;
use kernels::Kernel;
use std::{io::Write, path::PathBuf};

pub(super) struct Sample {
    engine: bool,
    phase: &'static str,
    pass: usize,
    ns: u64,
    cpu_ns: u64,
    checksum: u64,
    cpu_before: i32,
    cpu_after: i32,
}

#[test]
#[ignore = "explicit full-engine original16 paired device timing"]
fn actual_engine_algorithm_probe() {
    // Code.publish的既有测试捕获不可在首次计时中写盘；本测试最后统一导出。
    assert!(std::env::var_os("SHIM_EMIT_DIR").is_none());
    let cpu: usize = std::env::var("SHIM_BENCH_CPU").unwrap().parse().unwrap();
    let passes: usize = std::env::var("SHIM_ALGORITHM_PASSES")
        .unwrap()
        .parse()
        .unwrap();
    assert!((4..=100).contains(&passes));
    let budget: u64 = std::env::var("SHIM_ALGORITHM_BUDGET_SECONDS")
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=1800).contains(&budget));
    let deadline = Instant::now() + Duration::from_secs(budget);
    let stack_offset: u64 = std::env::var("SHIM_ALGORITHM_STACK_OFFSET")
        .unwrap()
        .parse()
        .unwrap();
    assert!([4096, 4080].contains(&stack_offset));
    let selected = std::env::var("SHIM_ALGORITHM_CASE").unwrap();
    let (kernel, nodes) = Kernel::selected(&selected);
    let directory = PathBuf::from(std::env::var_os("SHIM_ALGORITHM_DIR").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    let native_tid = unsafe { libc::gettid() };
    scheduling::pin(cpu, native_tid);
    let case = Case::new(kernel, nodes, cpu, stack_offset);
    assert_ne!(native_tid, case.tid);
    let mut samples = Vec::with_capacity(2 * (321 + passes));
    for engine in [false, true] {
        samples.push(case.measure(engine, "first", 0, deadline));
    }
    let mut versions = case.fixture.executor.observed_code();
    let mut stable = 0;
    let mut warmups = 0;
    for batch in 1..=320 {
        for engine in [true, false] {
            samples.push(case.measure(engine, "warmup", batch, deadline));
        }
        let current = case.fixture.executor.observed_code();
        stable = if current == versions { stable + 1 } else { 0 };
        versions = current;
        if stable >= 64 {
            warmups = batch;
            break;
        }
    }
    assert!(
        warmups > 0,
        "all published entries failed the original warm64 gate"
    );
    for pass in 0..passes {
        for engine in if pass % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        } {
            samples.push(case.measure(engine, "steady", pass, deadline));
        }
    }
    assert_eq!(
        case.fixture.executor.observed_code(),
        versions,
        "non-steady publication"
    );
    let output = case.report(&samples, warmups, native_tid, &versions);
    case.fixture
        .executor
        .export_observed_code(&directory.join("emission"))
        .unwrap();
    std::fs::write(directory.join("input.source"), kernel.source()).unwrap();
    case.finish();
    // 只有完整检查和真实close/join通过，才发布本输入的最终记录。
    std::fs::write(directory.join("samples.jsonl"), &output).unwrap();
    // libtest 的测试名可能没有换行；让完整 JSON 记录单独起行。
    std::io::stdout().write_all(b"\n").unwrap();
    std::io::stdout().write_all(output.as_bytes()).unwrap();
}
