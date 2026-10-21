use super::*;
use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

impl Process {
    pub fn spawn(case: Case) -> io::Result<Self> {
        let (control_read, control_write) = Self::pipe()?;
        let (metadata_read, metadata_write) = Self::pipe()?;
        // Move both sources above their reserved destinations before pre_exec;
        // neither dup2 can overwrite the other's source under descriptor pressure.
        let control_pass = rustix::io::fcntl_dupfd_cloexec(&control_read, 200)?;
        let metadata_pass = rustix::io::fcntl_dupfd_cloexec(&metadata_write, 200)?;
        let reader = control_pass.as_raw_fd();
        let writer = metadata_pass.as_raw_fd();
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["--exact", HELPER, "--test-threads=1", "--nocapture"])
            .env(CHILD, case.key())
            .env(
                "SHIM_NATIVE_INTERRUPT_PARENT",
                std::process::id().to_string(),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Between fork and exec only the two async-signal-safe syscalls run.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(reader, CONTROL) < 0 || libc::dup2(writer, METADATA) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let child = command.spawn()?;
        drop((control_read, metadata_write, control_pass, metadata_pass));
        Ok(Self {
            child,
            control: control_write,
            metadata: File::from(metadata_read),
            tid: None,
            tid_reaped: false,
            attached: false,
            main_status: None,
            deadline,
            log: format!("case={case:?}\n"),
            case,
        })
    }

    fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut descriptors = [-1; 2];
        if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe {
            (
                OwnedFd::from_raw_fd(descriptors[0]),
                OwnedFd::from_raw_fd(descriptors[1]),
            )
        })
    }
}
