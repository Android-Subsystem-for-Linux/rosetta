//! 派生独立测试子进程并建立控制/元数据非阻塞管道，经固定 FD 号传递。
use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
};

pub(super) struct SpawnedChild {
    pub child: Child,
    pub control: OwnedFd,
    pub metadata: File,
}

pub(super) fn spawn(
    helper: &str,
    child_env: (&str, &str),
    parent_env: &str,
    control_fd: i32,
    metadata_fd: i32,
) -> io::Result<SpawnedChild> {
    let (control_read, control_write) = nonblock_pipe()?;
    let (metadata_read, metadata_write) = nonblock_pipe()?;
    // Move both sources above their reserved destinations before pre_exec;
    // neither dup2 can overwrite the other's source under descriptor pressure.
    let control_pass = rustix::io::fcntl_dupfd_cloexec(&control_read, 200)?;
    let metadata_pass = rustix::io::fcntl_dupfd_cloexec(&metadata_write, 200)?;
    let reader = control_pass.as_raw_fd();
    let writer = metadata_pass.as_raw_fd();
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", helper, "--test-threads=1", "--nocapture"])
        .env(child_env.0, child_env.1)
        .env(parent_env, std::process::id().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: Between fork and exec only the two async-signal-safe dup2 syscalls run.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(reader, control_fd) < 0 || libc::dup2(writer, metadata_fd) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop((control_read, metadata_write, control_pass, metadata_pass));
    Ok(SpawnedChild {
        child,
        control: control_write,
        metadata: File::from(metadata_read),
    })
}

fn nonblock_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut descriptors = [-1; 2];
    // SAFETY: `descriptors` is a valid 2-element stack buffer for `pipe2`.
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` succeeded and initialized both file descriptors exclusively for this call.
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}
