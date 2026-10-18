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
                .map(|value| value.parse().expect("轮次须为整数"))
                .unwrap_or(5);
            assert!(passes > 0, "轮次须为正数");
            let only = std::env::args().nth(3).unwrap_or_else(|| "all".into());
            workloads::run(passes, &only);
            return;
        }
        Some("dbt-cold") => {
            let blocks = std::env::args()
                .nth(2)
                .map(|s| s.parse().expect("块数须为整数"))
                .unwrap_or(64);
            let repeats = std::env::args()
                .nth(3)
                .map(|s| s.parse().expect("重复数须为整数"))
                .unwrap_or(1000);
            dbt_kernels::run_cold(blocks, repeats);
            return;
        }
        Some("dbt") => {
            let iterations = std::env::args()
                .nth(2)
                .map(|s| s.parse().expect("迭代数须为整数"))
                .unwrap_or(10_000_000);
            let blocks = std::env::args()
                .nth(3)
                .map(|s| s.parse().expect("块数须为整数"))
                .unwrap_or(4096);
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
                .map(|s| s.parse().expect("次数须为整数"))
                .unwrap_or(200);
            let mut samples = Vec::with_capacity(count);
            for _ in 0..count {
                let t = Instant::now();
                unsafe {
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
        /* stoptest:sigstop 测试同形——fork+pause 子进程 +STOP/CONT/TERM
         * +waitpid(WSTOPPED);alarm 兜底。 */
        Some("stoptest") => unsafe {
            let pid = libc::fork();
            if pid == 0 {
                /* 与 SigstopTest.Correctness 的子进程同形:第二个线程睡眠,
                 * 主线程 pause——两个客体线程都需到达停止点。 */
                std::thread::spawn(|| loop {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                });
                loop {
                    libc::pause();
                }
            }
            libc::kill(pid, 19); // SIGSTOP
            std::thread::sleep(std::time::Duration::from_millis(800));
            /* 读 /proc/<pid>/stat 的 state 字段看子进程是否真停了 */
            /* 读子进程全部线程的 state */
            let tp = std::ffi::CString::new(std::format!("/proc/{pid}/task")).unwrap();
            let dir = libc::opendir(tp.as_ptr());
            if !dir.is_null() {
                loop {
                    let ent = libc::readdir(dir);
                    if ent.is_null() {
                        break;
                    }
                    let name = std::ffi::CStr::from_ptr((*ent).d_name.as_ptr())
                        .to_string_lossy()
                        .into_owned();
                    if !name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                        continue;
                    }
                    let sp = std::ffi::CString::new(std::format!("/proc/{pid}/task/{name}/stat"))
                        .unwrap();
                    let fd = libc::open(sp.as_ptr(), libc::O_RDONLY);
                    if fd < 0 {
                        continue;
                    }
                    let mut sb = [0u8; 256];
                    let rn = libc::read(fd, sb.as_mut_ptr().cast(), 255);
                    libc::close(fd);
                    if rn > 0 {
                        let stat = String::from_utf8_lossy(&sb[..rn as usize]).into_owned();
                        let state = stat
                            .rsplit(") ")
                            .next()
                            .unwrap_or("")
                            .chars()
                            .next()
                            .unwrap_or('?');
                        eprintln!("stoptest: task {name} state={state}");
                    }
                }
                libc::closedir(dir);
            }
            let mut status = 0i32;
            libc::alarm(10);
            let r = libc::waitpid(pid, &mut status, 2 /* WUNTRACED */);
            eprintln!(
                "stoptest: waitpid(WUNTRACED) => {r} status={status:#x} WIFSTOPPED={}",
                (status & 0xff) == 0x7f
            );
            libc::kill(pid, 18); // SIGCONT
            libc::alarm(0);
            libc::kill(pid, 9);
            let mut st2 = 0i32;
            libc::waitpid(pid, &mut st2, 0);
            eprintln!("stoptest: 收尾={st2:#x}");
            return;
        },
        /* stopstorm:sigstop 同形但多线程——N 线程各自 fork+STOP/CONT/TERM+wait */
        Some("stopstorm") => {
            let n: usize = std::env::args()
                .nth(2)
                .and_then(|v| v.parse().ok())
                .unwrap_or(8);
            let iters: usize = std::env::args()
                .nth(3)
                .and_then(|v| v.parse().ok())
                .unwrap_or(3);
            let t = Instant::now();
            let mut handles = Vec::new();
            for _ in 0..n {
                handles.push(std::thread::spawn(move || unsafe {
                    for _ in 0..iters {
                        let pid = libc::fork();
                        if pid == 0 {
                            loop {
                                libc::pause();
                            }
                        }
                        libc::kill(pid, 19);
                        libc::kill(pid, 18);
                        libc::kill(pid, 15);
                        let mut status = 0i32;
                        let r = libc::waitpid(pid, &mut status, 2);
                        if r < 0 {
                            eprintln!(
                                "stopstorm: waitpid 失败 errno={}",
                                *libc::__errno_location()
                            );
                        }
                        libc::kill(pid, 9);
                        let mut st2 = 0i32;
                        libc::waitpid(pid, &mut st2, 0);
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
            println!("stopstorm {}", t.elapsed().as_nanos());
            return;
        }
        /* forkstorm:N 线程 × M fork,测 fork 吞吐(sigstop 测试同形) */
        Some("forkstorm") => {
            let t = Instant::now();
            let mut handles = Vec::new();
            for _ in 0..4 {
                handles.push(std::thread::spawn(|| unsafe {
                    for _ in 0..3 {
                        let pid = sys4(220, 17, 0, 0, 0);
                        if pid == 0 {
                            sys4(93, 0, 0, 0, 0);
                            std::hint::unreachable_unchecked();
                        }
                        let mut st: i64 = 0;
                        sys4(260, u64::MAX, &mut st as *mut i64 as u64, 0, 0);
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
            println!("forkstorm {}", t.elapsed().as_nanos());
            return;
        }
        /* pipefork:pipe+fork+子写父读(测试 Subprocess 握手的同形复现),
         * alarm 兜底防挂死。 */
        Some("pipefork") => {
            let mut fds = [0i32; 2];
            unsafe { libc::pipe(fds.as_mut_ptr()) };
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                unsafe { libc::close(fds[0]) };
                let b = b'a';
                let w = unsafe { libc::write(fds[1], (&b) as *const u8 as *const _, 1) };
                eprintln!("pipefork: 子写 => {w}");
                std::process::exit(0);
            }
            unsafe {
                libc::close(fds[1]);
                libc::alarm(10);
            }
            let mut b = 0u8;
            let n = unsafe { libc::read(fds[0], (&raw mut b).cast(), 1) };
            eprintln!("pipefork: 父读 => {n} byte={}", b);
            unsafe {
                libc::alarm(0);
                libc::waitpid(pid, core::ptr::null_mut(), 0);
            }
            eprintln!("pipefork: 完成");
            return;
        }
        /* sleep30:供 procexe 的子进程 exec 目标 */
        Some("sleep30") => {
            unsafe { libc::sleep(30) };
            return;
        }
        /* procexe:fork+exec 后读 /proc/<pid>/exe(proc_test 卡点最小复现) */
        Some("procexe") => {
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                let c0 = std::ffi::CString::new("/bin/a64bench").unwrap();
                let c1 = std::ffi::CString::new("sleep30").unwrap();
                unsafe {
                    libc::execl(
                        c0.as_ptr(),
                        c0.as_ptr(),
                        c1.as_ptr(),
                        core::ptr::null::<u8>(),
                    );
                }
                std::process::exit(127);
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
            let path = std::format!("/proc/{pid}/exe");
            let cpath = std::ffi::CString::new(path.clone()).unwrap();
            let mut buf = [0u8; 256];
            let n = unsafe { libc::readlink(cpath.as_ptr(), buf.as_mut_ptr().cast(), 255) };
            let errno = unsafe { *libc::__errno_location() };
            let target = std::ffi::CStr::from_bytes_until_nul(&buf[..255.min(buf.len())])
                .map(|c| c.to_string_lossy().into_owned())
                .unwrap_or_default();
            eprintln!("procexe: readlink {path} => {n} errno={errno} target={target}");
            /* stat 与 cwd 一并验证 */
            let statp = std::format!("/proc/{pid}/stat");
            let cstat = std::ffi::CString::new(statp.clone()).unwrap();
            let fd = unsafe { libc::open(cstat.as_ptr(), libc::O_RDONLY) };
            let mut sb = [0u8; 512];
            let rn = if fd >= 0 {
                let r = unsafe { libc::read(fd, sb.as_mut_ptr().cast(), 511) };
                unsafe { libc::close(fd) };
                r
            } else {
                -1
            };
            let st = if rn > 0 {
                std::ffi::CStr::from_bytes_until_nul(&sb[..rn as usize])
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| String::from_utf8_lossy(&sb[..rn as usize]).into_owned())
            } else {
                String::new()
            };
            /* 与测试完全同形:O_DIRECTORY 开 /proc/<pid>,readlinkat 四个名 */
            let dirp = std::ffi::CString::new(std::format!("/proc/{pid}")).unwrap();
            let dfd = unsafe { libc::open(dirp.as_ptr(), libc::O_DIRECTORY) };
            for name in ["exe", "ns/net", "ns/pid", "ns/user", "cwd"] {
                let cn = std::ffi::CString::new(name).unwrap();
                let rn =
                    unsafe { libc::readlinkat(dfd, cn.as_ptr(), buf.as_mut_ptr().cast(), 255) };
                let e = unsafe { *libc::__errno_location() };
                let t = if rn > 0 {
                    std::ffi::CStr::from_bytes_until_nul(&buf[..rn as usize])
                        .map(|c| c.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                eprintln!("procexe: readlinkat {name} => {rn} errno={e} [{t}]");
            }
            unsafe { libc::close(dfd) };
            /* 自身 exe(测试的子进程是 exec /proc/self/exe 的产物) */
            let selfpath = std::ffi::CString::new("/proc/self/exe").unwrap();
            let sn = unsafe { libc::readlink(selfpath.as_ptr(), buf.as_mut_ptr().cast(), 255) };
            let serrno = unsafe { *libc::__errno_location() };
            let starget = std::ffi::CStr::from_bytes_until_nul(&buf[..255.min(buf.len())])
                .map(|c| c.to_string_lossy().into_owned())
                .unwrap_or_default();
            eprintln!("procexe: self/exe => {sn} errno={serrno} target={starget}");
            let cwdp = std::format!("/proc/{pid}/cwd");
            let ccwd = std::ffi::CString::new(cwdp.clone()).unwrap();
            let cn = unsafe { libc::readlink(ccwd.as_ptr(), buf.as_mut_ptr().cast(), 255) };
            eprintln!("procexe: stat fd={fd} read={rn} [{st}]");
            eprintln!("procexe: cwd => {cn}");
            /* ProcPidFile 全量 12 文件各读 1 字节(测试同形) */
            for name in [
                "auxv",
                "cmdline",
                "comm",
                "gid_map",
                "io",
                "maps",
                "stat",
                "status",
                "uid_map",
                "oom_score",
                "oom_score_adj",
                "coredump_filter",
            ] {
                let fp = std::ffi::CString::new(std::format!("/proc/{pid}/{name}")).unwrap();
                let t0 = std::time::Instant::now();
                let fd = unsafe { libc::open(fp.as_ptr(), libc::O_RDONLY) };
                let rn = if fd >= 0 {
                    let r = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), 1) };
                    unsafe { libc::close(fd) };
                    r
                } else {
                    -1
                };
                eprintln!(
                    "procexe: read {name} => {rn} ({}ms)",
                    t0.elapsed().as_millis()
                );
            }
            /* 僵尸态:子退出后不 wait,读 /proc/pid/stat 的 state 字段 */
            let pid2 = unsafe { libc::fork() };
            if pid2 == 0 {
                std::process::exit(42);
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            let statp2 = std::format!("/proc/{pid2}/stat");
            let cstat2 = std::ffi::CString::new(statp2).unwrap();
            let fd2 = unsafe { libc::open(cstat2.as_ptr(), libc::O_RDONLY) };
            let rn2 = if fd2 >= 0 {
                let r = unsafe { libc::read(fd2, sb.as_mut_ptr().cast(), 511) };
                unsafe { libc::close(fd2) };
                r
            } else {
                -1
            };
            let st2 = if rn2 > 0 {
                String::from_utf8_lossy(&sb[..rn2 as usize]).into_owned()
            } else {
                String::new()
            };
            eprintln!("procexe: zombie stat fd={fd2} read={rn2} [{st2}]");
            unsafe {
                libc::waitpid(pid2, core::ptr::null_mut(), 0);
            }
            unsafe {
                libc::kill(pid, 9);
                libc::waitpid(pid, core::ptr::null_mut(), 0);
            }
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
