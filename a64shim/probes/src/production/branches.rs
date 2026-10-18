//! 动态分支目标分布的产品 Engine 性能输入。
use super::{CODE, DATA, DATA_FILE, GuestImage, Harness, STACK, SYSCALL, image_difference};
use rustix::fs::ftruncate;
use std::{os::unix::fs::FileExt, time::Instant};

/// 动态目标来自 guest 内存，经过产品翻译、发布和生成码执行；目标体不同，
/// 计时后核对完整现场。映射、写源码和预热位于计时外。
pub(super) struct BranchPerformance;
impl BranchPerformance {
    const TARGETS: u64 = 0x1000000;
    const FILE_OFFSET: u64 = 32 << 20;

    fn fixture(count: usize, stride: usize) -> Result<Harness, String> {
        let harness = Harness::create(None)?;
        ftruncate(&harness.file, 40 << 20).map_err(|e| e.to_string())?;
        let mut program = vec![0xd503201f; 16];
        program.extend([
            0xf8676849, // LDR x9, [x2, x7].
            0xd61f0120, // BR x9.
            0x910020e7, // ADD x7, x7, #8.
            0x8a0300e7, // AND x7, x7, x3.
            0xf1000421, // SUBS x1, x1, #1.
            0x54ffff61, // B.NE loop (-5 words).
            0xd4000001,
        ]);
        harness.code(&program)?;
        let physical_stride = stride.min(4096);
        let bytes = (count * physical_stride).next_multiple_of(4096);
        let mut targets = vec![0xd503201fu32; bytes / 4];
        let mut addresses = Vec::with_capacity(count * 8);
        for index in 0..count {
            let pc = Self::TARGETS + (index * stride) as u64;
            let branch = ((CODE + 72) as i64 - (pc + 4) as i64) / 4;
            targets[index * physical_stride / 4] = 0x91000000 | (((index + 1) as u32) << 10);
            targets[index * physical_stride / 4 + 1] = 0x14000000 | (branch as u32 & 0x3ffffff);
            addresses.extend_from_slice(&pc.to_le_bytes());
        }
        harness
            .file
            .write_all_at(
                &targets
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>(),
                Self::FILE_OFFSET,
            )
            .map_err(|e| e.to_string())?;
        if stride < 4096 {
            harness.map(Self::TARGETS, bytes as u64, 5, Self::FILE_OFFSET)?;
        } else {
            for index in 0..count {
                harness.map(
                    Self::TARGETS + (index * stride) as u64,
                    4096,
                    5,
                    Self::FILE_OFFSET + index as u64 * 4096,
                )?;
            }
        }
        harness
            .file
            .write_all_at(&addresses, DATA_FILE)
            .map_err(|e| e.to_string())?;
        harness.map(
            DATA,
            addresses.len().next_multiple_of(4096) as u64,
            3,
            DATA_FILE,
        )?;
        Ok(harness)
    }

    fn measure(
        harness: &Harness,
        count: usize,
        stride: usize,
        iterations: u64,
    ) -> Result<u64, String> {
        let mut input = GuestImage {
            pc: CODE,
            sp: STACK + 4096,
            pstate: 0xa0000000,
            tpidr: 0x123456789abc,
            ..Default::default()
        };
        input.regs[1] = iterations;
        input.regs[2] = DATA;
        input.regs[3] = (count as u64 - 1) * 8;
        let start = Instant::now();
        let (state, actual, _) = harness.run(&input);
        let ns = start.elapsed().as_nanos() as u64;
        let n = count as u64;
        let remainder = iterations % n;
        let mut expected = input;
        expected.pc = CODE + 92;
        expected.regs[0] = (iterations / n) * (n * (n + 1) / 2) + remainder * (remainder + 1) / 2;
        expected.regs[1] = 0;
        expected.regs[7] = remainder * 8;
        expected.regs[9] = Self::TARGETS + ((iterations - 1) % n) * stride as u64;
        expected.pstate = 0x60000000;
        if state != SYSCALL || actual.regs != expected.regs || !actual.can_resume_same(&expected) {
            return Err(format!(
                "分支压力 count={count} stride={stride}: state={state}, {}",
                image_difference(&actual, &expected)
            ));
        }
        Ok(ns)
    }

    pub(super) fn run(iterations: u64) -> Result<(), String> {
        if iterations == 0 || iterations > 100_000_000 {
            return Err("分支迭代数须在 1..=100000000".into());
        }
        for (count, stride) in [
            (1, 16),
            (4, 16),
            (64, 16),
            (512, 16),
            (1024, 16),
            (64, 4096),
            (256, 4096),
            (64, 1 << 20),
        ] {
            let harness = Self::fixture(count, stride)?;
            Self::measure(&harness, count, stride, count as u64 * 1024)?;
            for pass in 0..5 {
                let ns = Self::measure(&harness, count, stride, iterations)?;
                println!(
                    "{{\"suite\":\"branches\",\"count\":{count},\"stride\":{stride},\"pass\":{pass},\"iterations\":{iterations},\"ns\":{ns}}}"
                );
            }
        }
        Ok(())
    }
}
