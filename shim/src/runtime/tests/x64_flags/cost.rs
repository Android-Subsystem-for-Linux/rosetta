//! 条件分派的同输入 A/B 诊断：编译、发布、首次与稳态分列；不代表普通程序性能。
use super::*;
use crate::runtime::tests::scheduling;
use records::{RECORDS, Record};
use std::{hint::black_box, time::Instant};

const QUERIES: usize = 64;
const CALLS: usize = 128;
const SAMPLES: usize = 16;

struct Probe {
    code: Arc<Executable>,
    bytes: usize,
    compile_ns: u128,
    publish_ns: u128,
}

impl Probe {
    fn new(condition: Option<u8>) -> Self {
        let mut bytes = Vec::new();
        if let Some(condition) = condition {
            for _ in 0..QUERIES {
                bytes.extend([0x70 | condition, 1, 0x90]);
            }
        }
        bytes.push(0x90);
        let source = Source::new(Isa::X64, 0x1000, bytes).unwrap();
        Self::compile(source)
    }

    fn compile(source: Source) -> Self {
        let started = Instant::now();
        let artifact = Compiler::compile(source, target()).unwrap();
        let compile_ns = started.elapsed().as_nanos();
        capture(&artifact);
        let bytes = artifact.code().len();
        let mut arena = Arena::new(1 << 20).unwrap();
        let started = Instant::now();
        let code = arena.publish(Arc::new(artifact)).unwrap();
        let publish_ns = started.elapsed().as_nanos();
        Self {
            code,
            bytes,
            compile_ns,
            publish_ns,
        }
    }

    fn batch(
        &self,
        execution: &mut ExecutionThread,
        state: &mut Frame,
        record: Record,
        calls: usize,
        cpu: usize,
        tid: i32,
    ) -> (u128, u64) {
        let mut output = vec![(false, 0u64); calls];
        black_box(&mut output);
        assert_eq!(scheduling::processor(tid), cpu as i32);
        let start_cpu = scheduling::cpu_ns(tid);
        let started = Instant::now();
        for result in &mut output {
            state.flags = OPAQUE | record.input_flags;
            state.deferred = record.deferred;
            // SAFETY: 片段只有有限的条件分支和 NOP，不访问 guest 内存。
            result.0 = matches!(
                unsafe { execution.run(&self.code, state, 0) },
                Ok(Stop::Boundary(ExitKind::Fallthrough))
            );
            result.1 = state.flags;
        }
        let wall = started.elapsed().as_nanos();
        let thread_cpu = scheduling::cpu_ns(tid) - start_cpu;
        assert_eq!(scheduling::processor(tid), cpu as i32);
        assert!(
            output
                .iter()
                .all(|&(ok, flags)| ok && flags == OPAQUE | record.flags),
            "{}",
            record.name
        );
        assert_eq!(state.pc, self.code.artifact().source().end());
        (wall, thread_cpu)
    }

    fn measure(
        &self,
        condition: Option<u8>,
        record: Record,
        cpu: usize,
        tid: i32,
        rows: &mut String,
    ) {
        let mut execution = ExecutionThread::new().unwrap();
        let mut state = record.frame();
        let name = condition.map_or_else(|| "empty".into(), |condition| format!("cc{condition}"));
        let (first_wall, first_cpu) = self.batch(&mut execution, &mut state, record, 1, cpu, tid);
        rows.push_str(&format!("{{\"phase\":\"prepare\",\"condition\":\"{name}\",\"record\":\"{}\",\"code_bytes\":{},\"compile_wall_ns\":{},\"publish_wall_ns\":{},\"first_wall_ns\":{first_wall},\"first_cpu_ns\":{first_cpu}}}\n",record.name,self.bytes,self.compile_ns,self.publish_ns));
        // 产物与入口固定，不做运行时编译：24 批预热后再核对连续 64 批地址不变。
        let address = self.code.mapping.execute.as_ptr() as usize + self.code.offset;
        for _ in 0..88 {
            self.batch(&mut execution, &mut state, record, CALLS, cpu, tid);
            assert_eq!(
                self.code.mapping.execute.as_ptr() as usize + self.code.offset,
                address
            );
        }
        for sample in 0..SAMPLES {
            let (wall, thread_cpu) =
                self.batch(&mut execution, &mut state, record, CALLS, cpu, tid);
            rows.push_str(&format!("{{\"phase\":\"steady\",\"condition\":\"{name}\",\"record\":\"{}\",\"sample\":{sample},\"calls\":{CALLS},\"queries_per_call\":{},\"wall_ns\":{wall},\"thread_cpu_ns\":{thread_cpu}}}\n",record.name,if condition.is_some() { QUERIES } else { 0 }));
        }
    }
}

#[test]
#[ignore = "layout diagnostic: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_flags::cost::incoming_layout_cost --ignored"]
fn incoming_layout_cost() {
    let (cpu, tid) = scheduling::current();
    let mut rows = String::new();
    for (name, condition) in [("materialized", 14), ("multiply-high-overflow", 12)] {
        let record = *RECORDS.iter().find(|record| record.name == name).unwrap();
        assert!((CONDITIONS[condition].predicate)(record.flags));
        for padding in [0u8, 1, 2, 3, 4, 5, 8, 13] {
            let mut bytes = Vec::new();
            for _ in 0..QUERIES {
                bytes.extend([0x70 | condition as u8, padding * 3]);
                for _ in 0..padding {
                    bytes.extend([0x48, 0x89, 0xd8]);
                }
            }
            bytes.push(0x90);
            let probe = Probe::compile(Source::new(Isa::X64, 0x1000, bytes).unwrap());
            let mut execution = ExecutionThread::new().unwrap();
            let mut state = record.frame();
            let registers = state.gpr;
            // SAFETY: 条件对固定输入恒真，跳过所有 MOV；片段没有 guest 访存。
            assert_eq!(
                unsafe { execution.run(&probe.code, &mut state, 0) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(state.gpr, registers);
            drop(execution);
            rows.push_str(&format!("{{\"phase\":\"layout\",\"record\":\"{name}\",\"condition\":{condition},\"skipped_moves_per_query\":{padding},\"entry\":{},\"code_bytes\":{}}}\n",probe.code.mapping.execute.as_ptr() as usize + probe.code.offset,probe.bytes));
            probe.measure(Some(condition as u8), record, cpu, tid, &mut rows);
        }
    }
    let directory = std::path::PathBuf::from(std::env::var_os("SHIM_EMIT_DIR").unwrap());
    std::fs::write(directory.join("condition-layout.jsonl"), &rows).unwrap();
    print!("\n{rows}");
}

#[test]
#[ignore = "device diagnostic: bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_flags::cost --ignored"]
fn incoming_condition_cost() {
    let (cpu, tid) = scheduling::current();
    let mut rows = format!(
        "{{\"phase\":\"method\",\"cpu\":{cpu},\"tid\":{tid},\"debug_assertions\":{},\"compiler\":\"{}\",\"scope\":\"standalone_condition_diagnostic\",\"native_reference\":false,\"whole_program\":false,\"input_reset_and_entry_exit_included\":true,\"empty_entry_subtracted\":false,\"warmup_batches\":88}}\n",
        cfg!(debug_assertions),
        Compiler::FINGERPRINT
    );
    let empty = Probe::new(None);
    empty.measure(None, RECORDS[0], cpu, tid, &mut rows);
    for condition in [0, 2, 4, 6, 8, 10, 12, 14] {
        let probe = Probe::new(Some(condition));
        for &record in RECORDS.iter().filter(|record| {
            matches!(
                record.name,
                "materialized"
                    | "add-byte-wrap"
                    | "adc-word-wrap"
                    | "rol-preserves-status"
                    | "ror-preserves-zero-sign"
                    | "shrd-word-overflow"
                    | "multiply-high-overflow"
                    | "shift-word-one"
            )
        }) {
            probe.measure(Some(condition), record, cpu, tid, &mut rows);
        }
    }
    let directory = std::path::PathBuf::from(std::env::var_os("SHIM_EMIT_DIR").unwrap());
    std::fs::write(directory.join("condition-cost.jsonl"), &rows).unwrap();
    print!("\n{rows}");
}
