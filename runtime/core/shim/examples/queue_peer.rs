//! 原 Go contextQueue 互通的独立设备入口。
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "queue_peer/layout.rs"]
mod layout;
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "queue_peer/peer.rs"]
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
    eprintln!("queue peer requires an AArch64 Android or Linux runtime");
    std::process::ExitCode::FAILURE
}
