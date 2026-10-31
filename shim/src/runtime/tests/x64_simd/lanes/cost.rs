//! PMOVMSKB整数内核的独立诊断：相同输入地址，编译/发布在外，保留入退场成本。
use super::*;
use crate::runtime::tests::boundary_cost::timing::Measurement;
use std::time::Instant;

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".global shim_test_mask_loop",
    ".hidden shim_test_mask_loop",
    ".type shim_test_mask_loop,%function",
    "shim_test_mask_loop:",
    "hint #38",
    "ldr q0,[x0]",
    "movi v1.16b,#255",
    "mov x3,#0",
    "1: ushr v16.16b,v0.16b,#7",
    "usra v16.8h,v16.8h,#7",
    "usra v16.4s,v16.4s,#14",
    "usra v16.2d,v16.2d,#28",
    "umov w2,v16.b[0]",
    "umov w17,v16.b[8]",
    "orr w2,w2,w17,lsl #8",
    "add x3,x3,x2",
    "eor v0.16b,v0.16b,v1.16b",
    "subs x1,x1,#1",
    "b.ne 1b",
    "mov x0,x3",
    "ret",
    ".global shim_test_mask_loop_end",
    ".hidden shim_test_mask_loop_end",
    "shim_test_mask_loop_end:",
);

unsafe extern "C" {
    fn shim_test_mask_loop(input: *const u8, count: u64) -> u64;
    fn shim_test_mask_loop_end();
}

const INPUT: [u8; 16] = [
    0x17, 0x80, 0x01, 0xff, 0x33, 0xa0, 0, 0x7f, 0xe4, 0x55, 0xcc, 0x42, 0x81, 0xfe, 0x24, 0x98,
];
const BYTES: &[u8] = &[
    0xf3, 0x0f, 0x6f, 0x03, 0x66, 0x0f, 0x74, 0xc9, 0x45, 0x31, 0xc0, 0x66, 0x0f, 0xd7, 0xd0, 0x49,
    0x01, 0xd0, 0x66, 0x0f, 0xef, 0xc1, 0x48, 0x83, 0xe9, 1, 0x75, 0xef, 0x4c, 0x89, 0xc0,
];

struct Probe {
    fixture: Fixture,
    code: Arc<Executable>,
    frame: Frame,
    expected: Frame,
    cpu: i32,
}

impl Probe {
    fn new(cpu: i32) -> Self {
        let mut fixture = Fixture::new(CAPACITY);
        fixture.write_bytes(SLOT as usize, &INPUT);
        let source = Source::new(Isa::X64, PC, BYTES).unwrap();
        let crate::frontend::Scan::Complete(block) =
            crate::frontend::Block::scan(PC, source, target().guest_a64()).unwrap()
        else {
            panic!("complete mask loop");
        };
        let artifact = Compiler::compile_block(block, target()).unwrap();
        capture(&artifact);
        let code = fixture.publish(artifact);
        let frame = state(&fixture);
        let mut expected = finish(&frame, BYTES.len());
        let mask = INPUT
            .iter()
            .enumerate()
            .fold(0u64, |mask, (i, byte)| mask | (u64::from(byte >> 7) << i));
        expected.gpr[0] = mask;
        expected.gpr[1] = 0;
        expected.gpr[2] = mask;
        expected.q[0] = INPUT;
        expected.q[1] = [255; 16];
        expected.flags = (frame.flags & !0x8d5) | 0x44;
        Self {
            fixture,
            code,
            frame,
            expected,
            cpu,
        }
    }

    fn sample(&mut self, native: bool, count: u64, repetitions: usize) -> u128 {
        let expected = self.expected_for(count);
        let mut output = vec![(u64::MAX, false); repetitions];
        std::hint::black_box(&mut output);
        let input = (self.fixture.memory.base() + SLOT) as *const u8;
        Measurement::cpu(self.cpu);
        let started = Instant::now();
        if native {
            for value in &mut output {
                // SAFETY: 输入窗口保留完整16字节，count>0；静态汇编只用caller-saved寄存器。
                *value = (unsafe { shim_test_mask_loop(input, count) }, true);
            }
        } else {
            for value in &mut output {
                self.frame.gpr[0] = 0;
                self.frame.gpr[1] = count;
                // SAFETY: 夹具持有代码与窗口，内核有限且只读取此输入，无并发映射变动。
                value.1 = matches!(
                    unsafe {
                        self.fixture.thread.run(
                            &self.code,
                            &mut self.frame,
                            self.fixture.memory.base(),
                        )
                    },
                    Ok(Stop::Boundary(ExitKind::Fallthrough))
                );
                value.0 = self.frame.gpr[0];
            }
        }
        let elapsed = started.elapsed().as_nanos();
        Measurement::cpu(self.cpu);
        assert!(output.iter().all(|value| *value == (expected.gpr[0], true)));
        if !native {
            assert_eq!(self.frame, expected);
        }
        elapsed
    }

    fn expected_for(&self, count: u64) -> Frame {
        let mut expected = self.expected.clone();
        let mask = self.expected.gpr[2];
        let sum = (count / 2) * 65535 + if !count.is_multiple_of(2) { mask } else { 0 };
        expected.gpr[0] = sum;
        expected.gpr[8] = sum;
        expected.gpr[2] = if !count.is_multiple_of(2) {
            mask
        } else {
            mask ^ 65535
        };
        if !count.is_multiple_of(2) {
            expected.q[0] = INPUT.map(|byte| !byte);
        }
        expected
    }

    fn native_emission(directory: &std::path::Path) -> u128 {
        let start = shim_test_mask_loop as *const () as usize;
        let end = shim_test_mask_loop_end as *const () as usize;
        // SAFETY: 两个静态汇编标签包围完整只读函数，期间没有卸载或改码。
        let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) };
        std::fs::write(directory.join("pmovmskb.native-code"), bytes).unwrap();
        xxhash_rust::xxh3::xxh3_128(bytes)
    }
}

#[test]
#[ignore = "bash shim/tools/device-tests.sh SERIAL REPORT MASK --release --env SHIM_BENCH_CPU=CPU x64_simd::lanes::cost --ignored"]
fn mask_loop_cost_against_same_input_native_algorithm() {
    let cpu: i32 = std::env::var("SHIM_BENCH_CPU")
        .expect("explicit pinned CPU")
        .parse()
        .unwrap();
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .unwrap()
        .trim();
    assert_eq!(allowed, cpu.to_string());
    let directory = std::env::var("SHIM_EMIT_DIR").unwrap();
    let directory = std::path::Path::new(&directory);
    let mut probe = Probe::new(cpu);
    let native_hash = Probe::native_emission(directory);
    let mut rows = format!(
        "{{\"record\":\"method\",\"workload\":\"mask_xor_accumulate\",\"cpu\":{cpu},\"release\":{},\"fingerprint\":\"{}\",\"source_isa\":\"x64\",\"reference_isa\":\"A64\",\"same_input_address\":\"{:#x}\",\"native_function\":\"{:#x}\",\"generated_entry\":\"{:#x}\",\"source_xxh3\":\"{:032x}\",\"native_code_xxh3\":\"{native_hash:032x}\",\"input_xxh3\":\"{:032x}\",\"samples\":16,\"warmup_batches\":24,\"includes\":\"input reset,call boundary,mask,xor,accumulation,counter,result classification\",\"excludes\":\"allocation,compile,publish,warmup,validation\",\"box64_reference\":false,\"product_measurement\":false}}\n",
        !cfg!(debug_assertions),
        Compiler::FINGERPRINT,
        probe.fixture.memory.base() + SLOT,
        shim_test_mask_loop as *const () as usize,
        probe.code.mapping.execute.as_ptr() as usize + probe.code.offset,
        xxhash_rust::xxh3::xxh3_128(BYTES),
        xxhash_rust::xxh3::xxh3_128(&INPUT),
    );
    for (count, repetitions) in [(1, 131072), (64, 8192), (4096, 256)] {
        for _ in 0..24 {
            probe.sample(true, count, repetitions);
            probe.sample(false, count, repetitions);
        }
        for sample in 0usize..16 {
            for native in if sample.is_multiple_of(2) {
                [true, false]
            } else {
                [false, true]
            } {
                let elapsed = probe.sample(native, count, repetitions);
                rows.push_str(&format!("{{\"record\":\"sample\",\"cpu\":{cpu},\"count\":{count},\"repetitions\":{repetitions},\"sample\":{sample},\"runner\":\"{}\",\"elapsed_ns\":{elapsed}}}\n",if native{"native"}else{"shim"}));
            }
        }
    }
    std::fs::write(directory.join("pmovmskb-cost.jsonl"), &rows).unwrap();
    print!("{rows}");
}
