// a64bench: 原生直跑与 rosetta 沙箱共用的分解式性能基准(musl 静态,自包含)。
// 维度:整数 ALU、NEON、顺序访存(含足迹扫描)、系统调用、fork、页填充。
// 计算类各跑两遍:p1 含冷翻译,p2 为热稳态。
use std::hint::black_box;
use std::time::Instant;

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
        unsafe { black_box(sys4(172, 0, 0, 0, 0)); }
    }
    println!("syscall_null {}", t.elapsed().as_nanos());
}

fn fork_loop() {
    let t = Instant::now();
    for _ in 0..5 {
        unsafe {
            let pid = sys4(220, 17, 0, 0, 0);
            if pid == 0 {
                sys4(93, 0, 0, 0, 0);
                std::hint::unreachable_unchecked();
            }
            let mut st: i64 = 0;
            sys4(260, u64::MAX, &mut st as *mut i64 as u64, 0, 0);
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
        /* forkonly:fork×5 纯克隆+等待,迭代间零输出(隔离 println 变量) */
        Some("forkonly") => {
            let t = Instant::now();
            for _ in 0..5 {
                unsafe {
                    let pid = sys4(220, 17, 0, 0, 0);
                    if pid == 0 {
                        sys4(93, 0, 0, 0, 0);
                        std::hint::unreachable_unchecked();
                    }
                    let mut st: i64 = 0;
                    sys4(260, u64::MAX, &mut st as *mut i64 as u64, 0, 0);
                }
            }
            println!("fork_loop {}", t.elapsed().as_nanos());
            return;
        }
        /* rmw16:只跑 16MB 足迹 RMW(P1 病理复现) */
        Some("rmw16") => unsafe {
            let el = rmw(16 << 20, 2);
            println!("rmw_16m {el}");
            return;
        },
        /* forkraw:单次 clone+wait4 即退出(最小复现) */
        Some("forkraw") => unsafe {
            eprintln!("forkraw: clone…");
            let pid = sys4(220, 17, 0, 0, 0);
            if pid == 0 {
                sys4(93, 0, 0, 0, 0);
                std::hint::unreachable_unchecked();
            }
            eprintln!("forkraw: forked pid={pid}, wait4…");
            let mut st: i64 = 0;
            sys4(260, u64::MAX, &mut st as *mut i64 as u64, 0, 0);
            eprintln!("forkraw: reaped st={st:#x}");
            return;
        },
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
