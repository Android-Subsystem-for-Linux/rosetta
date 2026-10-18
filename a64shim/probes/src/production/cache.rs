//! 持久缓存与合批发布的产品 Engine 性能对照。
use super::{CODE, DATA, DATA_FILE, GuestImage, Harness, STACK, SYSCALL, image_difference};
use std::{
    os::unix::fs::FileExt,
    time::{Duration, Instant},
};

pub(super) struct CachePerformance;
impl CachePerformance {
    fn publication(count: usize, batch: bool) -> Result<u64, String> {
        use a64shim::{
            abi::GuestPc,
            arena::table::Geometry,
            translate::{EntryContract, block},
        };
        let harness = Harness::create(None)?;
        let mut page = vec![0xd503201f; 1024];
        let mut emissions = Vec::new();
        let geometry = Geometry::for_capacity(harness.engine.ready().capacity).unwrap();
        for index in 0..count {
            let mut words = vec![0xd503201f; 32];
            words.extend([0xd2800000 | (((index + 1) as u32) << 5), 0xd4000001]);
            page[index * 64..index * 64 + words.len()].copy_from_slice(&words);
            emissions.push(
                block::compile(
                    GuestPc(CODE + index as u64 * 256),
                    &words,
                    EntryContract::canonical(None),
                    geometry,
                )
                .map_err(|e| e.to_string())?,
            );
        }
        harness.code(&page)?;
        let elapsed = harness
            .engine
            .probe_publication(emissions, batch, || Ok(()))?;
        for index in 0..count {
            let input = GuestImage {
                pc: CODE + index as u64 * 256,
                sp: STACK + 4096,
                ..Default::default()
            };
            let (state, actual, _) = harness.run(&input);
            let mut expected = input;
            expected.regs[0] = (index + 1) as u64;
            expected.pc += 34 * 4;
            if state != SYSCALL
                || actual.regs[0] != expected.regs[0]
                || !actual.can_resume_same(&expected)
            {
                return Err("published batch native execution mismatch".into());
            }
        }
        Ok(elapsed)
    }
    fn program(kernel: &str) -> Vec<u32> {
        let mut words = vec![0xd503201f; 16];
        let branch = |delta: i32| 0x54000001 | (((delta as u32) & 0x7ffff) << 5);
        match kernel {
            "integer" => words.extend([
                0x91000400,
                0xca040063,
                0x91001ca5,
                0xf1000421,
                branch(-4),
                0xd4000001,
            ]),
            "load_store" => words.extend([
                0xf9400043,
                0x91000463,
                0xf9000043,
                0x91000400,
                0xf1000421,
                branch(-5),
                0xd4000001,
            ]),
            "indirect" => words.extend([
                0x10000049,
                0xd61f0120,
                0x91000400,
                0xf1000421,
                branch(-3),
                0xd4000001,
            ]),
            "indirect_dynamic" => words.extend([
                0xf9400049, // LDR x9, [x2]: target remains a runtime value.
                0xd61f0120,
                0x91000400,
                0xf1000421,
                branch(-3),
                0xd4000001,
            ]),
            "indirect_dynamic4" => words.extend([
                0xd2800007, // MOV x7, #0.
                0xf8676849, // LDR x9, [x2, x7].
                0xd61f0120,
                0x91000400,
                0x14000006,
                0x91000400,
                0x14000004,
                0x91000400,
                0x14000002,
                0x91000400,
                0x910020e7, // ADD x7, x7, #8.
                0x927d04e7, // AND x7, x7, #24.
                0xf1000421,
                branch(-12),
                0xd4000001,
            ]),
            "call_return" => words.extend([
                0xf1000421,
                0x94000005,
                branch(-2),
                0xd4000001,
                0xd503201f,
                0xd503201f,
                0x91000400,
                0xd65f03c0,
            ]),
            _ => unreachable!("known performance kernel"),
        }
        words
    }
    fn measure(harness: &Harness, kernel: &str, iterations: u64) -> Result<u64, String> {
        let dynamic4_targets = [CODE + 76, CODE + 84, CODE + 92, CODE + 100];
        let data = if kernel == "indirect_dynamic" {
            CODE + 72
        } else {
            0
        };
        harness
            .file
            .write_all_at(&data.to_le_bytes(), DATA_FILE)
            .map_err(|e| e.to_string())?;
        if kernel == "indirect_dynamic4" {
            let bytes: Vec<u8> = dynamic4_targets
                .into_iter()
                .flat_map(u64::to_le_bytes)
                .collect();
            harness
                .file
                .write_all_at(&bytes, DATA_FILE)
                .map_err(|e| e.to_string())?;
        }
        let mut input = GuestImage {
            pc: CODE,
            sp: STACK + 4096,
            ..Default::default()
        };
        input.regs[1] = iterations;
        input.regs[2] = DATA;
        input.regs[4] = 0x12345678;
        let start = Instant::now();
        let (state, actual, _) = harness.run(&input);
        let elapsed = start.elapsed().as_nanos() as u64;
        let mut expected = input;
        expected.regs[0] = iterations;
        expected.regs[1] = 0;
        expected.pstate = 0x60000000;
        expected.pc = CODE
            + if kernel == "call_return" {
                80
            } else {
                Self::program(kernel).len() as u64 * 4
            };
        match kernel {
            "integer" => {
                expected.regs[3] = if iterations & 1 == 1 {
                    expected.regs[4]
                } else {
                    0
                };
                expected.regs[5] = iterations.wrapping_mul(7);
            }
            "load_store" => {
                expected.regs[3] = iterations;
                let mut value = [0u8; 8];
                harness
                    .file
                    .read_exact_at(&mut value, DATA_FILE)
                    .map_err(|e| e.to_string())?;
                if u64::from_le_bytes(value) != iterations {
                    return Err(format!(
                        "load/store benchmark data={} expected={iterations} state={state}: {}",
                        u64::from_le_bytes(value),
                        image_difference(&actual, &expected)
                    ));
                }
            }
            "indirect" | "indirect_dynamic" => expected.regs[9] = CODE + 72,
            "indirect_dynamic4" => {
                expected.regs[7] = (iterations & 3) * 8;
                expected.regs[9] = dynamic4_targets[((iterations - 1) & 3) as usize];
            }
            "call_return" => expected.regs[30] = CODE + 72,
            _ => unreachable!(),
        }
        if state != SYSCALL
            || actual.regs[0] != expected.regs[0]
            || !actual.can_resume_same(&expected)
        {
            return Err(format!(
                "{kernel} performance context mismatch: {}",
                image_difference(&actual, &expected)
            ));
        }
        Ok(elapsed)
    }
    fn sample(
        directory: &str,
        kernel: &str,
        iterations: u64,
        enabled: bool,
    ) -> Result<u64, String> {
        // The fixture intentionally uses the original fixed systrap stub layout.
        // Keep one Engine alive at a time, as in an actual executor process.
        let harness = Harness::create(enabled.then(|| directory.into()))?;
        harness.code(&Self::program(kernel))?;
        Self::measure(&harness, kernel, 10_000)?;
        std::thread::sleep(Duration::from_millis(20));
        let elapsed = Self::measure(&harness, kernel, iterations)?;
        Ok(elapsed)
    }
    pub(super) fn run(directory: &str) -> Result<(), String> {
        for kernel in [
            "integer",
            "load_store",
            "indirect",
            "indirect_dynamic",
            "indirect_dynamic4",
            "call_return",
        ] {
            // 固定工作量，版本间 A/B 不由各自校准速度改变输入规模。
            let iterations = 40_000_000;
            for pair in 0..16 {
                let (off_ns, on_ns) = if pair & 1 == 0 {
                    (
                        Self::sample(directory, kernel, iterations, false)?,
                        Self::sample(directory, kernel, iterations, true)?,
                    )
                } else {
                    let on_ns = Self::sample(directory, kernel, iterations, true)?;
                    (Self::sample(directory, kernel, iterations, false)?, on_ns)
                };
                eprintln!(
                    "CACHE_PERF {{\"kernel\":\"{kernel}\",\"pair\":{pair},\"iterations\":{iterations},\"off_ns\":{off_ns},\"on_ns\":{on_ns},\"checksum\":{iterations}}}"
                );
            }
        }
        for kind in ["integer", "memory"] {
            for count in [2usize, 4, 8, 16, 32, 64] {
                let mut words: Vec<_> = (0..count - 1)
                    .map(|i| {
                        if kind == "integer" {
                            0x91000400
                        } else {
                            [0xf9400043, 0x91000463, 0xf9000043][i % 3]
                        }
                    })
                    .collect();
                words.push(0xd4000001);
                let (compile, decode, candidate, bytes, faults) =
                    a64shim::runtime::cache::CacheRuntime::probe_costs(&words, 1000);
                eprintln!(
                    "CACHE_COST {{\"kind\":\"{kind}\",\"words\":{count},\"compile_ns\":{compile},\"decode_ns\":{decode},\"candidate_ns\":{candidate},\"bytes\":{bytes},\"faults\":{faults}}}"
                );
            }
        }
        for count in [2usize, 8, 16] {
            for pair in 0..16 {
                let (single, batch) = if pair & 1 == 0 {
                    (
                        Self::publication(count, false)?,
                        Self::publication(count, true)?,
                    )
                } else {
                    let batch = Self::publication(count, true)?;
                    (Self::publication(count, false)?, batch)
                };
                eprintln!(
                    "CACHE_PUBLICATION {{\"blocks\":{count},\"pair\":{pair},\"single_ns\":{single},\"batch_ns\":{batch}}}"
                );
            }
        }
        Ok(())
    }
}
