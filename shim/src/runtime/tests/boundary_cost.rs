//! 显式设备计时：独立 Native C ABI 与真实 Engine 入退场，不代表产品耗时。

pub(in crate::runtime::tests) mod kernel;
pub(in crate::runtime::tests) mod timing;

use super::*;
use kernel::Kernel;
use std::{io::Write, time::Duration};
use timing::Measurement;

const SEED: u64 = 0x2468_ace0_1357_9bdf;
const SAMPLES: usize = 8;

#[repr(align(32))]
struct Window([u8; 64]);

struct Case<'a> {
    kernel: Kernel,
    count: u64,
    repetitions: usize,
    executable: &'a Executable,
}

impl Case<'_> {
    fn series<'a>(empty: &'a Executable, loop_code: &'a Executable) -> [Case<'a>; 4] {
        [
            (Kernel::Nop, 0, 131072, empty),
            (Kernel::Loop, 1, 131072, loop_code),
            (Kernel::Loop, 64, 8192, loop_code),
            (Kernel::Loop, 4096, 256, loop_code),
        ]
        .map(|(kernel, count, repetitions, executable)| Case {
            kernel,
            count,
            repetitions,
            executable,
        })
    }

    fn isa(&self) -> Isa {
        self.executable.artifact().source().isa()
    }

    fn input_flags(&self) -> u64 {
        match self.isa() {
            Isa::A64 => 0,
            Isa::X64 => 0x202,
        }
    }

    fn expected(&self) -> u64 {
        SEED.wrapping_add(if self.kernel == Kernel::Loop {
            self.count
        } else {
            0
        })
    }

    fn warmup(&self, thread: &mut ExecutionThread, frame: &mut Frame, base: u64) {
        let call = self.kernel.function();
        let flags = self.input_flags();
        for _ in 0..(self.repetitions / 16).max(16) {
            // SAFETY: 两个静态汇编核只使用参数寄存器，Loop的count恒为正数。
            assert_eq!(unsafe { call(SEED, self.count) }, self.expected());
            frame.gpr[0] = SEED;
            frame.gpr[1] = self.count;
            frame.flags = flags;
            // SAFETY: 代码、Frame、窗口在整个有限执行期间存活，且没有并发映射变动。
            assert_eq!(
                unsafe { thread.run(self.executable, frame, base) }.unwrap(),
                Stop::Boundary(ExitKind::Fallthrough)
            );
            assert_eq!(frame.gpr[0], self.expected());
        }
    }

    fn row(&self, sample: usize, order: usize, runner: &str, value: Measurement) -> String {
        format!(
            "{{\"record\":\"sample\",\"isa\":\"{:?}\",\"workload\":\"{}\",\"count\":{},\"repetitions\":{},\"sample\":{},\"order\":{},\"runner\":\"{}\",\"cpu_before\":{},\"cpu_after\":{},\"elapsed_ns\":{},\"ns_per_call\":{:.6},\"checksum\":\"{:016x}\"}}\n",
            self.isa(),
            self.kernel.name(),
            self.count,
            self.repetitions,
            sample,
            order,
            runner,
            value.cpu_before,
            value.cpu_after,
            value.elapsed.as_nanos(),
            value.elapsed.as_nanos() as f64 / self.repetitions as f64,
            value.checksum
        )
    }
}

#[test]
#[ignore = "bash shim/tools/device-tests.sh SERIAL REPORT 80 --release --env SHIM_BENCH_CPU=7 boundary_cost::boundary_cost_probe --ignored"]
fn boundary_cost_probe() {
    let expected_cpu: i32 = std::env::var("SHIM_BENCH_CPU")
        .expect("SHIM_BENCH_CPU is required")
        .parse()
        .expect("SHIM_BENCH_CPU must be a decimal CPU number");
    assert!(expected_cpu >= 0);
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .expect("current thread affinity must be available")
        .trim();
    assert_eq!(
        allowed,
        expected_cpu.to_string(),
        "pin this test thread to exactly SHIM_BENCH_CPU"
    );
    let directory = std::env::var("SHIM_EMIT_DIR").expect("SHIM_EMIT_DIR is required");
    let directory = std::path::Path::new(&directory);
    std::fs::create_dir_all(directory).unwrap();
    let mut arena = Arena::new(65536).unwrap();
    let empty = Kernel::Nop.publish(Isa::A64, &mut arena, directory);
    let loop_code = Kernel::Loop.publish(Isa::A64, &mut arena, directory);
    let x64_empty = Kernel::Nop.publish(Isa::X64, &mut arena, directory);
    let x64_loop = Kernel::Loop.publish(Isa::X64, &mut arena, directory);
    let cases = Case::series(&empty, &loop_code)
        .into_iter()
        .chain(Case::series(&x64_empty, &x64_loop));
    let mut thread = ExecutionThread::new().unwrap();
    let mut frame = Frame::new(Isa::A64);
    let mut window = Window([0; 64]);
    let base = window.0.as_mut_ptr() as u64;
    let mut rows = String::new();
    rows.push_str(&format!(
        "{{\"record\":\"method\",\"artifact\":\"standalone_native_test\",\"debug_assertions\":{},\"compiler_fingerprint\":\"{}\",\"expected_cpu\":{expected_cpu},\"cpus_allowed_list\":\"{allowed}\",\"frame_address\":\"{:#018x}\",\"window_base\":\"{base:#018x}\",\"aslr_layout_fixed\":false,\"seed\":\"{SEED:016x}\",\"samples_per_case\":{SAMPLES},\"timer\":\"Instant_per_batch_no_subtraction\",\"inputs\":\"same_seed_and_count_reset_each_call\",\"engine_reset\":\"Frame_x0_x1_flags_included\",\"native_collection\":\"u64_and_true_boundary_per_call_included\",\"engine_collection\":\"Result_Stop_classification_and_u64_per_call_included\",\"return_buffer\":\"same_value_boundary_shape_initialized_and_black_boxed_before_timer\",\"x64_scope\":\"integer_loop_and_boundary_diagnostic\",\"x64_native_reference_isa\":\"A64\",\"x64_same_isa_machine_code\":false,\"x64_box64_reference\":false,\"product_ratio_supported\":false,\"outside_timing\":\"compile_publish_arena_thread_frame_buffer_allocation_initialization_warmup_cpu_checks_checksum_export\"}}\n",
        cfg!(debug_assertions),
        Compiler::FINGERPRINT,
        &frame as *const Frame as usize,
    ));
    for case in cases {
        frame = Frame::new(case.isa());
        case.warmup(&mut thread, &mut frame, base);
        for sample in 0..SAMPLES {
            let (native, engine) = if sample.is_multiple_of(2) {
                let native = case.native_batch(expected_cpu);
                let engine = case.engine_batch(&mut thread, &mut frame, base, expected_cpu);
                rows.push_str(&case.row(sample, 0, "native", native));
                rows.push_str(&case.row(sample, 1, "engine", engine));
                (native, engine)
            } else {
                let engine = case.engine_batch(&mut thread, &mut frame, base, expected_cpu);
                let native = case.native_batch(expected_cpu);
                rows.push_str(&case.row(sample, 0, "engine", engine));
                rows.push_str(&case.row(sample, 1, "native", native));
                (native, engine)
            };
            assert_eq!(native.checksum, engine.checksum);
            assert_ne!(native.elapsed, Duration::ZERO);
            assert_ne!(engine.elapsed, Duration::ZERO);
        }
    }
    let path = directory.join("boundary-cost.jsonl");
    std::fs::write(&path, &rows).unwrap();
    std::io::stdout().write_all(rows.as_bytes()).unwrap();
    eprintln!("boundary timing diagnostic saved to {}", path.display());
}
