//! 普通程序测试的独立执行进程；程序与 rootfs 只由原 Go Sentry 处理。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "hosted_peer/logging.rs"]
mod logging;
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "hosted_peer/peer.rs"]
mod peer;
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "hosted_peer/transport.rs"]
mod transport;

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
fn main() -> std::process::ExitCode {
    logging::install();
    match peer::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hosted_peer pid={}: {error}", std::process::id());
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
)))]
fn main() -> std::process::ExitCode {
    eprintln!("hosted peer requires AArch64 Android or Linux");
    std::process::ExitCode::FAILURE
}
