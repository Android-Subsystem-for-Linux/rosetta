//! 相同点积输入下的原生、DMB对照模型与shim调用成本；不是Box64或产品测量。
use super::*;
use crate::runtime::tests::boundary_cost::timing::Measurement;
use std::time::Instant;

impl Dot {
    fn sample(&mut self, runner: Runner, count: usize, repetitions: usize, cpu: i32) -> u128 {
        let expected = self.expected(count);
        self.fixture
            .write_bytes(OUTPUT as usize, &expected.q[1].map(|byte| !byte));
        let mut output = vec![([0xff; 16], false); repetitions];
        std::hint::black_box(&mut output);
        Measurement::cpu(cpu);
        let started = Instant::now();
        for value in &mut output {
            *value = self.call(runner, count as u64);
        }
        let elapsed = started.elapsed().as_nanos();
        Measurement::cpu(cpu);
        assert!(
            output.iter().all(|value| *value == (expected.q[1], true)),
            "{runner:?} count={count}"
        );
        if matches!(runner, Runner::Shim) {
            assert_eq!(self.state, expected);
        }
        elapsed
    }
}

#[test]
#[ignore = "bash shim/tools/device-tests.sh SERIAL REPORT MASK --release --env SHIM_BENCH_CPU=CPU x64_simd::multiply::dot::cost --ignored"]
fn same_input_dot_loop_separates_native_fence_model_and_shim_cost() {
    let cpu: i32 = std::env::var("SHIM_BENCH_CPU")
        .expect("explicit pinned CPU")
        .parse()
        .unwrap();
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    assert_eq!(
        status
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .unwrap()
            .trim(),
        cpu.to_string()
    );
    let directory = std::env::var("SHIM_EMIT_DIR").unwrap();
    let directory = std::path::Path::new(&directory);
    let mut dot = Dot::new();
    Dot::capture_native(directory);
    let input = dot.fixture.bytes();
    let mut rows = format!(
        "{{\"record\":\"method\",\"workload\":\"packed_dot_product\",\"cpu\":{cpu},\"release\":{},\"fingerprint\":\"{}\",\"source_xxh3\":\"{:032x}\",\"initial_window_xxh3\":\"{:032x}\",\"left_address\":\"{:#x}\",\"right_address\":\"{:#x}\",\"samples\":16,\"warmup_batches\":8,\"includes\":\"input reset,call boundary,loop,output collection,result classification\",\"excludes\":\"allocation,compile,publish,warmup,validation\",\"ordered_native_is_a_model\":true,\"box64_reference\":false,\"product_measurement\":false}}\n",
        !cfg!(debug_assertions),
        Compiler::FINGERPRINT,
        xxhash_rust::xxh3::xxh3_128(BYTES),
        xxhash_rust::xxh3::xxh3_128(&input),
        dot.fixture.memory.base() + LEFT,
        dot.fixture.memory.base() + RIGHT
    );
    let runners = [Runner::Native, Runner::OrderedModel, Runner::Shim];
    for (count, repetitions) in [(1, 131072), (64, 8192), (MAX_COUNT, 256)] {
        for _ in 0..8 {
            for runner in runners {
                dot.sample(runner, count, repetitions, cpu);
            }
        }
        for sample in 0..16 {
            for step in 0..3 {
                let runner = runners[(sample + step) % 3];
                let elapsed = dot.sample(runner, count, repetitions, cpu);
                rows.push_str(&format!("{{\"record\":\"sample\",\"cpu\":{cpu},\"count\":{count},\"repetitions\":{repetitions},\"sample\":{sample},\"runner\":\"{runner:?}\",\"elapsed_ns\":{elapsed}}}\n"));
            }
        }
    }
    std::fs::write(directory.join("dot-cost.jsonl"), &rows).unwrap();
    print!("{rows}");
}
