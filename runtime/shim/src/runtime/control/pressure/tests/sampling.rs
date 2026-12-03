use super::*;
use std::os::fd::AsRawFd;

#[test]
fn sampler_reuses_its_cloexec_directory_and_counts_real_descriptor_changes() {
    const CHILD: &str = "SHIM_PRESSURE_SAMPLING_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // FD 清点使用独立测试进程，避免其他并行测试打开/关闭文件影响差值。
        // 不调整进程或宿主的 RLIMIT。
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::sampler_reuses_its_cloexec_directory_and_counts_real_descriptor_changes"
                ),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let mut monitor = PressureMonitor::new(Arc::new(PressureWake::default())).unwrap();
    assert!(
        rustix::io::fcntl_getfd(&monitor.directory)
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
    let baseline = monitor.sample().unwrap();
    assert!(baseline.open_count >= 1);
    let buffer = monitor.buffer.as_ptr();
    let directory = monitor.directory.as_raw_fd();
    for _ in 0..128 {
        assert_eq!(monitor.sample().unwrap(), baseline);
        assert_eq!(monitor.buffer.as_ptr(), buffer);
        assert_eq!(monitor.directory.as_raw_fd(), directory);
    }
    let files: Vec<_> = (0..16)
        .map(|_| std::fs::File::open("/dev/null").unwrap())
        .collect();
    let burst = monitor.sample().unwrap();
    assert_eq!(burst.open_count, baseline.open_count + 16);
    assert_eq!(burst.soft_limit, baseline.soft_limit);
    drop(files);
    assert_eq!(monitor.sample().unwrap(), baseline);
    drop(monitor);
    assert_eq!(
        std::fs::read_link(format!("/proc/self/fd/{directory}"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
}
