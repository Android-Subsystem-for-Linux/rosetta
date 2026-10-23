use super::*;
use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

impl Process {
    pub fn spawn(case: Case) -> io::Result<Self> {
        let (reader, control) = Self::pipe()?;
        let (metadata, writer) = Self::pipe()?;
        let control_pass = rustix::io::fcntl_dupfd_cloexec(&reader, 200)?;
        let metadata_pass = rustix::io::fcntl_dupfd_cloexec(&writer, 200)?;
        let control_fd = control_pass.as_raw_fd();
        let metadata_fd = metadata_pass.as_raw_fd();
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["--exact", HELPER, "--test-threads=1", "--nocapture"])
            .env(CHILD, case.key())
            .env(PARENT, std::process::id().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Only these async-signal-safe syscalls run between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(control_fd, CONTROL) < 0 || libc::dup2(metadata_fd, METADATA) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn()?;
        drop((reader, writer, control_pass, metadata_pass));
        Ok(Self {
            child,
            control,
            metadata: File::from(metadata),
            tid: None,
            reaped: false,
            attached: false,
            status: None,
            deadline: Instant::now() + Duration::from_secs(20),
            log: format!("case={case:?}\n"),
            case,
        })
    }

    fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fd = [-1; 2];
        if unsafe { libc::pipe2(fd.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { (OwnedFd::from_raw_fd(fd[0]), OwnedFd::from_raw_fd(fd[1])) })
    }
}
