//! 专用 socketpair 互操作输入。只在 Android arm64 执行,不属于 baseline。
#[cfg(target_os = "android")]
fn main() {
    use a64shim::runtime::sys;
    use std::io::Write;
    if std::env::args().nth(1).as_deref() == Some("--self-read") {
        sys::NativeReadProbe::run().expect("本进程源页读取");
        println!("PASS self_read scatter EFAULT reusable_buffer");
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--cache-pipe") {
        let bytes = sys::CachePipeProbe::run().expect("原生缓存管道检查");
        println!("PASS cache_pipe backpressure_bytes={bytes} default_SIGPIPE_EPIPE");
        return;
    }
    let fd: i32 = std::env::args().nth(1).expect("控制 FD").parse().expect("FD 数字");
    let uid: u32 = std::env::args().nth(2).expect("可信创建 UID").parse().expect("UID 数字");
    let mut fds = sys::take_fds(vec![fd]).expect("接管控制 FD");
    futures_lite::future::block_on(async {
        let server = sys::ControlServer::start(fds.pop().unwrap(), uid).await.expect("P2P 服务握手");
        println!("READY {} {}", sys::pid(), sys::native_tid());
        std::io::stdout().flush().unwrap();
        server.closed().await;
    });
}

#[cfg(not(target_os = "android"))]
fn main() {
    panic!("控制互操作探针只用于 Android arm64");
}
