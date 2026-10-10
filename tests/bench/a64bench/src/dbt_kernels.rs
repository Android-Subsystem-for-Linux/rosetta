//! 计划 §6 的固定 A64 指令核。相同静态 ELF 在原生与容器内运行,
//! 每次输出计时和校验值;所有准备、清零和输出位于计时范围外。
use std::{arch::asm, time::Instant};

type Kernel = unsafe fn(u64, *mut u64) -> u64;

#[inline(never)]
unsafe fn cpu_int(iterations: u64, _: *mut u64) -> u64 {
    let mut value = 3u64;
    asm!(
        "mov x4, xzr",
        "mov x3, x0",
        "2:",
        "add x0, x0, x3",
        "mul x2, x0, x3",
        "eor x3, x2, x0, lsl #5",
        "sub x0, x3, #7",
        "adds x4, x4, #1",
        "cmp x4, x1",
        "b.ne 2b",
        inout("x0") value, in("x1") iterations, out("x2") _, out("x3") _, out("x4") _, options(nostack)
    );
    value
}

#[inline(never)]
unsafe fn rmw_run(iterations: u64, data: *mut u64) -> u64 {
    let value;
    asm!(
        "2:",
        "ldr x2, [x0]",
        "add x2, x2, #1",
        "str x2, [x0]",
        "add x0, x0, #8",
        "subs x1, x1, #1",
        "b.ne 2b",
        inout("x0") data => _, inout("x1") iterations => _, out("x2") value,
        options(nostack)
    );
    value
}

#[inline(never)]
unsafe fn rmw_adds(iterations: u64, data: *mut u64) -> u64 {
    let value;
    asm!(
        "2:",
        "ldr x2, [x0]",
        "add x2, x2, #1",
        "str x2, [x0]",
        "adds x0, x0, #8",
        "ldr x3, [x0]",
        "add x3, x3, #1",
        "str x3, [x0]",
        "subs x1, x1, #1",
        "b.ne 2b",
        inout("x0") data => _, inout("x1") iterations => _, out("x2") value, out("x3") _,
        options(nostack)
    );
    value
}

#[inline(never)]
unsafe fn rmw_regoffset(iterations: u64, data: *mut u64) -> u64 {
    let value;
    asm!(
        "mov x4, x1",
        "mov x3, xzr",
        "2:",
        "ldr x1, [x0, x3]",
        "add x1, x1, #1",
        "str x1, [x0, x3]",
        "adds x3, x3, #8",
        "subs x4, x4, #1",
        "b.ne 2b",
        in("x0") data, inout("x1") iterations => value, out("x3") _, out("x4") _,
        options(nostack)
    );
    value
}

#[inline(never)]
unsafe fn simd_regoffset(iterations: u64, data: *mut u64) -> u64 {
    asm!(
        "mov x4, x1",
        "mov x3, xzr",
        "mov x2, #16",
        "2:",
        "ldr q0, [x0, x3]",
        "ldr q1, [x0, x2]",
        "add v0.4s, v0.4s, v1.4s",
        "str q0, [x0, x3]",
        "adds x3, x3, #16",
        "add x2, x2, #16",
        "subs x4, x4, #1",
        "b.ne 2b",
        in("x0") data, in("x1") iterations, out("x2") _, out("x3") _, out("x4") _,
        out("v0") _, out("v1") _, options(nostack)
    );
    *data
}

#[inline(never)]
unsafe fn sp_dense(iterations: u64, _: *mut u64) -> u64 {
    let value;
    asm!(
        "sub sp, sp, #64",
        "mov x0, #0",
        "2:",
        "str x0, [sp]",
        "ldr x2, [sp]",
        "add x0, x2, #1",
        "stp x0, x2, [sp, #16]",
        "ldp x3, x4, [sp, #16]",
        "add x0, x3, #1",
        "subs x1, x1, #1",
        "b.ne 2b",
        "add sp, sp, #64",
        out("x0") value, inout("x1") iterations => _, out("x2") _, out("x3") _, out("x4") _
    );
    value
}

#[inline(never)]
unsafe fn ibranch_mono(iterations: u64, data: *mut u64) -> u64 {
    asm!(
        "mov x7, xzr",
        "adr x9, 3f",
        "str x9, [x0]",
        "mov x10, xzr",
        "2:",
        "ldr x9, [x0, x7]",
        "br x9",
        "3:",
        "add x10, x10, #1",
        "subs x1, x1, #1",
        "b.ne 2b",
        "str x10, [x0, #8]",
        in("x0") data, inout("x1") iterations => _, out("x7") _, out("x9") _, out("x10") _, options(nostack)
    );
    *data.add(1)
}

#[inline(never)]
unsafe fn ibranch_poly4(iterations: u64, data: *mut u64) -> u64 {
    asm!(
        "mov x7, xzr",
        "adr x9, 3f", "str x9, [x0]",
        "adr x9, 4f", "str x9, [x0, #8]",
        "adr x9, 5f", "str x9, [x0, #16]",
        "adr x9, 6f", "str x9, [x0, #24]",
        "mov x10, xzr", "mov x11, xzr", "mov x12, xzr", "mov x13, xzr",
        "2:",
        "ldr x9, [x0, x7]", "br x9",
        "3:", "add x10, x10, #1", "add x7, x7, #8", "and x7, x7, #24", "b 7f",
        "4:", "add x11, x11, #1", "add x7, x7, #8", "and x7, x7, #24", "b 7f",
        "5:", "add x12, x12, #1", "add x7, x7, #8", "and x7, x7, #24", "b 7f",
        "6:", "add x13, x13, #1", "add x7, x7, #8", "and x7, x7, #24",
        "7:",
        "subs x1, x1, #1",
        "b.ne 2b",
        "str x10, [x0, #32]", "str x11, [x0, #40]", "str x12, [x0, #48]", "str x13, [x0, #56]",
        in("x0") data, inout("x1") iterations => _, out("x7") _, out("x9") _,
        out("x10") _, out("x11") _, out("x12") _, out("x13") _, options(nostack)
    );
    (4..8).map(|index| *data.add(index)).sum()
}

#[inline(never)]
unsafe fn callret(iterations: u64, _: *mut u64) -> u64 {
    let value;
    let observed_lr: u64;
    let expected_lr: u64;
    asm!(
        "mov x0, #0",
        "mov x2, x1",
        "mov x6, x30",
        "2:",
        "subs x2, x2, #1",
        "bl 3f",
        "5:",
        "b.ne 2b",
        "mov x30, x6",
        "b 4f",
        "3:", "mov x5, x30", "add x0, x0, #1", "ret",
        "4:",
        "adr x7, 5b",
        out("x0") value, in("x1") iterations, out("x2") _, out("x5") observed_lr,
        out("x6") _, out("x7") expected_lr, out("x30") _, options(nostack)
    );
    assert_eq!(
        observed_lr, expected_lr,
        "callee 看到的 LR 不等于逻辑返回点"
    );
    value
}

/// fib(18) 递归调用树的调用次数:C(n) = 2*fib(n+1) - 1。
const FIB18_CALLS: u64 = 8361;
const FIB18: u64 = 2584;

/// 递归 fib(18):返回目标随调用点交替,覆盖嵌套返回和多调用点返回预测。
/// iterations 为调用总数,必须是 FIB18_CALLS 的整数倍。
#[inline(never)]
unsafe fn call_tree(iterations: u64, _: *mut u64) -> u64 {
    let value;
    asm!(
        "mov x21, x1",
        "mov x22, xzr",
        "2:",
        "mov x0, #18",
        "bl 3f",
        "add x22, x22, x0",
        "subs x21, x21, #1",
        "b.ne 2b",
        "b 4f",
        "3:",
        "cmp x0, #2",
        "b.lo 5f",
        "stp x29, x30, [sp, #-32]!",
        "stp x19, x20, [sp, #16]",
        "mov x19, x0",
        "sub x0, x19, #1",
        "bl 3b",
        "mov x20, x0",
        "sub x0, x19, #2",
        "bl 3b",
        "add x0, x0, x20",
        "ldp x19, x20, [sp, #16]",
        "ldp x29, x30, [sp], #32",
        "5:",
        "ret",
        "4:",
        "mov x0, x22",
        inout("x1") iterations / FIB18_CALLS => _, out("x0") value,
        out("x21") _, out("x22") _, out("x30") _
    );
    value
}

/// 8 层线性调用链:每次迭代 8 次调用与 8 次非叶返回。
#[inline(never)]
unsafe fn call_chain(iterations: u64, _: *mut u64) -> u64 {
    let value;
    asm!(
        "mov x21, x1",
        "mov x22, xzr",
        "2:",
        "mov x0, xzr",
        "bl 11f",
        "add x22, x22, x0",
        "subs x21, x21, #1",
        "b.ne 2b",
        "b 9f",
        "11:", "stp x29, x30, [sp, #-16]!", "bl 12f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "12:", "stp x29, x30, [sp, #-16]!", "bl 13f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "13:", "stp x29, x30, [sp, #-16]!", "bl 14f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "14:", "stp x29, x30, [sp, #-16]!", "bl 15f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "15:", "stp x29, x30, [sp, #-16]!", "bl 16f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "16:", "stp x29, x30, [sp, #-16]!", "bl 17f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "17:", "stp x29, x30, [sp, #-16]!", "bl 18f", "ldp x29, x30, [sp], #16", "add x0, x0, #1", "ret",
        "18:", "add x0, x0, #1", "ret",
        "9:",
        "mov x0, x22",
        in("x1") iterations, out("x0") value, out("x21") _, out("x22") _, out("x30") _
    );
    value
}

fn expected_cpu(mut iterations: u64) -> u64 {
    let (mut value, mut other) = (3u64, 3u64);
    while iterations != 0 {
        value = value.wrapping_add(other);
        other = value.wrapping_mul(other) ^ value.wrapping_shl(5);
        value = other.wrapping_sub(7);
        iterations -= 1;
    }
    value
}

fn report(name: &str, pass: usize, iterations: u64, ns: u128, checksum: u64) {
    println!("{{\"suite\":\"dbt\",\"kernel\":\"{name}\",\"pass\":{pass},\"iterations\":{iterations},\"ns\":{ns},\"checksum\":{checksum}}}");
}

/// 新代码只在 RW 页准备,刷 cache 后再发布 EXEC 权限。构造阶段和
/// guest 的 IC 通知不计入冷取用吞吐,首轮可能命中持久缓存,单独记录。
unsafe fn cold_blocks(blocks: usize, warm_repeats: usize) {
    let bytes = (blocks * 16 + 4095) & !4095;
    let code = libc::mmap(
        std::ptr::null_mut(),
        bytes,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        -1,
        0,
    );
    assert_ne!(code, libc::MAP_FAILED, "冷块 mmap 失败");
    let words = code.cast::<u32>();
    let mut expected = 0u64;
    for index in 0..blocks {
        expected += index as u64;
        words.add(index * 4).write(0xd2800000 | (index as u32) << 5); // mov x0,#index
        words.add(index * 4 + 1).write(0xd65f03c0); // ret
        words.add(index * 4 + 2).write(0xd503201f);
        words.add(index * 4 + 3).write(0xd503201f);
    }
    // 16 字节步长覆盖所有 A64 cache line,无需依赖客体 CTR 的来源。
    for offset in (0..bytes).step_by(16) {
        asm!("dc cvau, {address}", address = in(reg) code.cast::<u8>().add(offset), options(nostack));
    }
    asm!("dsb ish", options(nostack));
    for offset in (0..bytes).step_by(16) {
        asm!("ic ivau, {address}", address = in(reg) code.cast::<u8>().add(offset), options(nostack));
    }
    asm!("dsb ish", "isb", options(nostack));
    assert_eq!(
        libc::mprotect(code, bytes, libc::PROT_READ | libc::PROT_EXEC),
        0,
        "冷块 mprotect 失败"
    );
    for pass in 1..=4 {
        let repeats = if pass == 1 { 1 } else { warm_repeats };
        let start = Instant::now();
        let mut checksum = 0u64;
        for _ in 0..repeats {
            for index in 0..blocks {
                let function: unsafe extern "C" fn() -> u64 =
                    std::mem::transmute(code.cast::<u8>().add(index * 16));
                checksum = checksum.wrapping_add(function());
            }
        }
        let ns = start.elapsed().as_nanos();
        assert_eq!(checksum, expected * repeats as u64, "冷块调用或返回值错误");
        report(
            "cold_blocks",
            pass,
            blocks as u64 * repeats as u64,
            ns,
            checksum,
        );
    }
    assert_eq!(libc::munmap(code, bytes), 0, "冷块 munmap 失败");
}

pub fn run(iterations: u64, blocks: usize) {
    assert!(iterations != 0, "迭代数不能为零");
    assert!((1..=65536).contains(&blocks), "冷块数须在 1..=65536");
    let cpu_value = expected_cpu(iterations);
    let kernels: &[(&str, Kernel)] = &[
        ("cpu_int", cpu_int),
        ("rmw_run", rmw_run),
        ("rmw_adds", rmw_adds),
        ("rmw_regoffset", rmw_regoffset),
        ("simd_regoffset", simd_regoffset),
        ("sp_dense", sp_dense),
        ("ibranch_mono", ibranch_mono),
        ("ibranch_poly4", ibranch_poly4),
        ("callret", callret),
        ("call_tree", call_tree),
        ("call_chain", call_chain),
    ];
    for (name, function) in kernels {
        // 流式核的足迹必须相同;默认限制在 32/64 MiB,计时记录包含实际 n。
        let streaming = name.starts_with("rmw_") || *name == "simd_regoffset";
        let count = if streaming {
            iterations.min(4_000_000)
        } else if *name == "call_tree" {
            (iterations / FIB18_CALLS).max(1) * FIB18_CALLS
        } else if *name == "call_chain" {
            (iterations / 8).max(1)
        } else {
            iterations
        };
        let words = if *name == "simd_regoffset" {
            count as usize * 2 + 2
        } else if streaming {
            count as usize + 1
        } else {
            8192
        };
        let mut data = vec![0u64; words];
        for pass in 1..=4 {
            data.fill(if *name == "simd_regoffset" {
                0x0000000100000001
            } else {
                0
            });
            let start = Instant::now();
            let value = unsafe { function(count, data.as_mut_ptr()) };
            let ns = start.elapsed().as_nanos();
            let checksum = match *name {
                "rmw_run" | "rmw_regoffset" => {
                    assert_eq!(value, 1);
                    assert!(
                        data[..count as usize].iter().all(|value| *value == 1),
                        "{name} 全量写入错误"
                    );
                    count
                }
                "rmw_adds" => {
                    assert_eq!(data[0], 1);
                    assert_eq!(data[count as usize], 1);
                    assert!(
                        data[1..count as usize].iter().all(|value| *value == 2),
                        "rmw_adds 全量写入错误"
                    );
                    count * 2
                }
                "simd_regoffset" => {
                    assert_eq!(value, 0x0000000200000002);
                    assert!(
                        data[..count as usize * 2]
                            .iter()
                            .all(|value| *value == 0x0000000200000002),
                        "SIMD 全量写入错误"
                    );
                    assert!(data[count as usize * 2..]
                        .iter()
                        .all(|value| *value == 0x0000000100000001));
                    count * 8
                }
                "ibranch_poly4" => {
                    for state in 0..4 {
                        assert_eq!(
                            data[4 + state],
                            count / 4 + u64::from((state as u64) < count % 4)
                        );
                    }
                    assert_eq!(value, count);
                    value
                }
                _ => {
                    let expected = match *name {
                        "cpu_int" => cpu_value,
                        "sp_dense" => count.wrapping_mul(2),
                        "call_tree" => count / FIB18_CALLS * FIB18,
                        "call_chain" => count * 8,
                        _ => count,
                    };
                    assert_eq!(value, expected, "{name} 校验值错误");
                    value
                }
            };
            report(name, pass, count, ns, checksum);
        }
    }
    unsafe { cold_blocks(blocks, 1) };
}

/// 仅定位多入口路径:首轮每入口一次,热轮重复到足够稳定的计时长度。
pub fn run_cold(blocks: usize, warm_repeats: usize) {
    assert!((1..=65536).contains(&blocks), "块数须在 1..=65536");
    assert!(
        (1..=1_000_000).contains(&warm_repeats),
        "热轮重复数须在 1..=1000000"
    );
    unsafe { cold_blocks(blocks, warm_repeats) };
}
