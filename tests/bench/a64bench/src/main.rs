// a64bench: 原生直跑与 rosetta 沙箱共用的分解式性能基准(musl 静态,自包含)。
// 维度:整数 ALU、NEON、顺序访存(含足迹扫描)、系统调用、fork、页填充。
// 计算类各跑两遍:p1 含冷翻译,p2 为热稳态。
use std::hint::black_box;
use std::time::Instant;
mod dbt_kernels;
mod workloads;

#[inline(always)]
unsafe fn sys4(n: u64, a: u64, b: u64, c: u64, d: u64) -> i64 {
    let r: i64;
    std::arch::asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a => r,
        in("x1") b, in("x2") c, in("x3") d,
        options(nostack, preserves_flags)
    );
    r
}

#[inline(always)]
unsafe fn sys6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let r: i64;
    std::arch::asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a => r,
        in("x1") b, in("x2") c, in("x3") d, in("x4") e, in("x5") f,
        options(nostack, preserves_flags)
    );
    r
}

unsafe fn mmap(len: usize) -> *mut u8 {
    sys6(222, 0, len as u64, 3, 0x22, u64::MAX, 0) as *mut u8
}

fn cpu_int() {
    for pass in 1..=2 {
        let t = Instant::now();
        let (mut a, mut b, mut c, mut d): (u64, u64, u64, u64) = (3, 5, 7, 9);
        for _ in 0..100_000_000u64 {
            a = black_box(a.wrapping_add(b << 1));
            c = black_box(a.wrapping_mul(d));
            b = black_box(c ^ b.rotate_right(7));
            d = black_box(b.wrapping_sub((a as i64 >> 3) as u64));
        }
        let el = t.elapsed().as_nanos();
        black_box((a, b, c, d));
        println!("cpu_int {} {}", pass, el);
    }
}

unsafe fn cpu_simd() {
    let buf = mmap(64 << 10);
    for pass in 1..=2 {
        let t = Instant::now();
        for _ in 0..200 {
            let mut p = buf;
            let end = buf.add(64 << 10);
            while p < end {
                std::arch::asm!(
                    "ld1 {{v0.4s, v1.4s, v2.4s, v3.4s}}, [{p}]",
                    "add v0.4s, v0.4s, v1.4s",
                    "add v2.4s, v2.4s, v3.4s",
                    "st1 {{v0.4s}}, [{p}], #16",
                    "st1 {{v2.4s}}, [{p}], #16",
                    p = inout(reg) p,
                    out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                    options(nostack, preserves_flags)
                );
                p = p.add(32);
            }
        }
        let el = t.elapsed().as_nanos();
        println!("cpu_simd {} {}", pass, el);
    }
}

unsafe fn rmw(bytes: usize, passes: u64) -> u128 {
    let buf = mmap(bytes) as *mut u64;
    let n = bytes / 8;
    let t = Instant::now();
    for _ in 0..passes {
        for i in 0..n {
            *buf.add(i) = black_box(black_box(*buf.add(i)).wrapping_add(1));
        }
    }
    t.elapsed().as_nanos()
}

unsafe fn mem_seq() {
    for pass in 1..=2 {
        let el = rmw(1 << 20, 4);
        println!("mem_seq {} {}", pass, el);
    }
}

unsafe fn rmw_sizes() {
    for (name, bytes, passes) in [
        ("rmw_64k", 64usize << 10, 200u64),
        ("rmw_256k", 256usize << 10, 50),
        ("rmw_1m", 1usize << 20, 12),
        ("rmw_16m", 16usize << 20, 2),
    ] {
        let el = rmw(bytes, passes);
        println!("{} {}", name, el);
    }
}

fn syscall_null() {
    let t = Instant::now();
    for _ in 0..20_000 {
        unsafe {
            black_box(sys4(172, 0, 0, 0, 0));
        }
    }
    println!("syscall_null {}", t.elapsed().as_nanos());
}

fn syscall_null_stress(calls: u64, passes: usize) {
    assert!((1..=10_000_000).contains(&calls), "调用次数须为1～10000000");
    assert!((2..=100).contains(&passes), "轮次须为2～100");
    let pid = unsafe { sys4(172, 0, 0, 0, 0) };
    assert!(pid > 0, "getpid 返回错误");
    let mut records = Vec::with_capacity(passes);
    for pass in 0..passes {
        let mut checksum = 0_u64;
        let started = Instant::now();
        for _ in 0..calls {
            checksum = checksum.wrapping_add(unsafe { sys4(172, 0, 0, 0, 0) } as u64);
        }
        let ns = started.elapsed().as_nanos();
        assert_eq!(checksum, pid as u64 * calls);
        records.push((pass, ns, checksum));
    }
    for (pass, ns, checksum) in records {
        println!(
            "{{\"suite\":\"syscall\",\"operation\":\"getpid\",\"pass\":{pass},\"calls\":{calls},\"ns\":{ns},\"pid\":{pid},\"checksum\":{checksum}}}"
        );
    }
}

unsafe fn fork_exit_wait() {
    let pid = sys4(220, 17, 0, 0, 0);
    assert!(pid >= 0, "fork 失败: {pid}");
    if pid == 0 {
        sys4(93, 0, 0, 0, 0);
        std::hint::unreachable_unchecked();
    }
    let mut st: i64 = 0;
    let waited = sys4(260, pid as u64, &mut st as *mut i64 as u64, 0, 0);
    assert_eq!(waited, pid, "wait4 没有回收对应子进程");
    assert_eq!(st, 0, "fork 子进程没有成功退出");
}

fn fork_loop() {
    let t = Instant::now();
    for _ in 0..5 {
        unsafe {
            fork_exit_wait();
        }
    }
    println!("fork_loop {}", t.elapsed().as_nanos());
}

fn page_touch() {
    let t = Instant::now();
    for _ in 0..3 {
        unsafe {
            let p = mmap(256 << 20);
            let mut q = p;
            while q < p.add(256 << 20) {
                *q = 0;
                q = q.add(4096);
            }
            sys4(215, p as u64, (256 << 20) as u64, 0, 0);
        }
    }
    println!("page_touch {}", t.elapsed().as_nanos());
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("syscall-null") => {
            let calls = std::env::args()
                .nth(2)
                .map_or(Ok(200_000), |value| value.parse::<u64>())
                .expect("调用次数须为整数");
            let passes = std::env::args()
                .nth(3)
                .map_or(Ok(5), |value| value.parse::<usize>())
                .expect("轮次须为整数");
            syscall_null_stress(calls, passes);
            return;
        }
        Some("dbt-normal") => {
            let passes = std::env::args()
                .nth(2)
                .map_or(5, |value| value.parse().expect("轮次须为整数"));
            assert!(passes > 0, "轮次须为正数");
            let only = std::env::args().nth(3).unwrap_or_else(|| "all".into());
            workloads::run(passes, &only);
            return;
        }
        Some("dbt-cold") => {
            let blocks = std::env::args()
                .nth(2)
                .map_or(64, |s| s.parse().expect("块数须为整数"));
            let repeats = std::env::args()
                .nth(3)
                .map_or(1000, |s| s.parse().expect("重复数须为整数"));
            dbt_kernels::run_cold(blocks, repeats);
            return;
        }
        Some("dbt") => {
            let iterations = std::env::args()
                .nth(2)
                .map_or(10_000_000, |s| s.parse().expect("迭代数须为整数"));
            let blocks = std::env::args()
                .nth(3)
                .map_or(4096, |s| s.parse().expect("块数须为整数"));
            dbt_kernels::run(iterations, blocks);
            return;
        }
        // 生命周期验收的 OCI init:零 syscall 热循环。外部在同一
        // sentry 中发起 Exec,随后 Pause/Stop,验证新 task 启动与退出闸。
        Some("spinidle") => loop {
            std::hint::spin_loop();
        },
        // forkloop [次数]:子进程立即 _exit,父进程 wait4;逐次计时并输出
        // 中位数与分位数。顺序 fork 时子进程退出后执行端回到空闲池,
        // 衡量的是池命中的 fork/退出/回收往返。
        Some("forkloop") => {
            let count: usize = std::env::args()
                .nth(2)
                .map_or(200, |s| s.parse().expect("次数须为整数"));
            let mut samples = Vec::with_capacity(count);
            for _ in 0..count {
                let t = Instant::now();
                unsafe {
                    fork_exit_wait();
                }
                samples.push(t.elapsed().as_micros() as u64);
            }
            let first = samples[0];
            let slow = samples.iter().filter(|us| **us > 100_000).count();
            // 每 50 次的中位数,观察往返耗时是否随次数增长。
            let trend: Vec<u64> = samples
                .chunks(50)
                .map(|chunk| {
                    let mut chunk = chunk.to_vec();
                    chunk.sort_unstable();
                    chunk[chunk.len() / 2]
                })
                .collect();
            samples.sort_unstable();
            let at = |q: f64| samples[((samples.len() - 1) as f64 * q) as usize];
            println!(
                "{{\"suite\":\"fork\",\"count\":{count},\"first_us\":{first},\"over_100ms\":{slow},\"trend_us\":{trend:?},\"p50_us\":{},\"p90_us\":{},\"p99_us\":{},\"max_us\":{}}}",
                at(0.5),
                at(0.9),
                at(0.99),
                samples[samples.len() - 1]
            );
            return;
        }
        /* forkonly:fork×5 纯克隆+等待,迭代间零输出(隔离 println 变量) */
        Some("forkonly") => {
            fork_loop();
            return;
        }
        _ => {}
    }
    cpu_int();
    unsafe {
        cpu_simd();
        mem_seq();
        rmw_sizes();
    }
    syscall_null();
    fork_loop();
    page_touch();
}
