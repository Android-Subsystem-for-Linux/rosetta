//! 零 syscall 循环中，信号只标记，缓存内联安全点接管现场。

fn main() {
    if std::env::args().any(|arg| arg == "--poll-bench-raw") {
        a64shim_probes::run_poll_bench(None, true)
    }
    if std::env::args().any(|arg| arg == "--poll-bench") {
        a64shim_probes::run_poll_bench(None, false)
    }
    let jit = std::env::args().any(|arg| arg == "--jit");
    let two_threads = std::env::args().any(|arg| arg == "--two-threads");
    a64shim_probes::run_interrupt_safe_probe(None, jit, two_threads, false, false)
}
