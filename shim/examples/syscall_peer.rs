//! 原生 syscall 互通测试入口。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "syscall_peer/peer.rs"]
mod peer;

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
fn main() -> std::io::Result<()> {
    peer::run()
}

#[cfg(not(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
)))]
fn main() -> std::process::ExitCode {
    eprintln!("syscall peer requires an AArch64 Android or Linux runtime");
    std::process::ExitCode::FAILURE
}
