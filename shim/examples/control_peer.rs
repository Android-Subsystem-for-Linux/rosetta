//! 现有 Go 控制探针的独立 peer；仅验证通用控制连接、资源引用和 FD 压力。

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "control_peer/commands.rs"]
mod commands;
#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
#[path = "control_peer/pressure.rs"]
mod pressure;

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("control peer: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
))]
fn run() -> std::io::Result<()> {
    use shim::runtime::{control::ControlServer, files::Table};
    use std::{
        io::{self, Write},
        os::fd::{FromRawFd, OwnedFd},
        sync::Arc,
    };

    let invalid = |message| io::Error::new(io::ErrorKind::InvalidInput, message);
    let mut arguments = std::env::args().skip(1);
    if arguments.next().as_deref() != Some("3") {
        return Err(invalid(
            "expected control FD 3 from the Go driver's ExtraFiles",
        ));
    }
    let uid = arguments
        .next()
        .ok_or_else(|| invalid("missing trusted creator UID"))?
        .parse()
        .map_err(|_| invalid("invalid trusted creator UID"))?;
    let _directory = arguments
        .next()
        .ok_or_else(|| invalid("missing Go probe temporary directory"))?;
    if arguments.next().is_some() {
        return Err(invalid(
            "unexpected peer mode; this peer only validates control",
        ));
    }
    // 这个测试入口只由受信 Go 驱动调用；ExtraFiles 将控制 socket 的唯一
    // 所有权交付为 FD 3。仅在此接管一次，后续生命周期均由安全 FD API 管理。
    let fd = unsafe { OwnedFd::from_raw_fd(3) };
    let table = Arc::new(Table::default());
    futures_lite::future::block_on(async {
        let server = ControlServer::start(fd, uid, Arc::clone(&table))?.await?;
        println!("READY");
        io::stdout().flush()?;
        std::thread::Builder::new()
            .name("shim-control-stdio".into())
            .spawn(move || {
                if let Err(error) = commands::run(table) {
                    eprintln!("control peer stdio: {error}");
                    std::process::exit(1);
                }
            })?;
        // 控制连接结束即返回 main 并退出进程。不能 join 仍阻塞于 stdin
        // 的命令线程，否则 Go 驱动的 out-of-sync 关闭检查会一直等待。
        server.run().await
    })
}

#[cfg(not(all(
    target_arch = "aarch64",
    any(target_os = "android", target_os = "linux")
)))]
fn main() -> std::process::ExitCode {
    eprintln!("control peer requires an AArch64 Android or Linux runtime");
    std::process::ExitCode::FAILURE
}
