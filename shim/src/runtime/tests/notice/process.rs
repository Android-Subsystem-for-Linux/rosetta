use super::*;
use std::{
    io::Read,
    os::unix::process::CommandExt,
    process::{Child as Process, Command, Stdio},
    time::{Duration, Instant},
};

pub(super) struct Child {
    pub process: Process,
    pub writer: OwnedFd,
    metadata: File,
    pub tid: Option<i32>,
    deadline: Instant,
    pub trace: String,
    pub reaped_thread: bool,
    pub complete: bool,
}

impl Child {
    pub fn new(test: &str, case: &str) -> Self {
        let (reader, writer) = Self::pipe();
        let (metadata, output) = Self::pipe();
        let input = rustix::io::fcntl_dupfd_cloexec(&reader, 200).unwrap();
        let output = rustix::io::fcntl_dupfd_cloexec(&output, 200).unwrap();
        let (input_fd, output_fd) = (input.as_raw_fd(), output.as_raw_fd());
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                test,
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CASE, case)
            .env(PARENT, std::process::id().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: The child closure only performs async-signal-safe dup2 on inherited FDs.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(input_fd, CONTROL) < 0 || libc::dup2(output_fd, METADATA) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        Self {
            process: command.spawn().unwrap(),
            writer,
            metadata: File::from(metadata),
            tid: None,
            deadline: Instant::now() + Duration::from_secs(30),
            trace: format!("test={test} case={case}\n"),
            reaped_thread: false,
            complete: false,
        }
    }

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        // SAFETY: fds has exactly the two writable slots required by pipe2.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
            0
        );
        // SAFETY: Successful pipe2 transferred both distinct FDs to this owner.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    pub fn deadline(&self) {
        assert!(
            Instant::now() < self.deadline,
            "notice deadline: {}",
            self.trace
        );
    }

    pub fn metadata(&mut self) -> [u64; 4] {
        let mut line = Vec::new();
        loop {
            self.deadline();
            let mut byte = [0];
            match self.metadata.read(&mut byte) {
                Ok(0) => panic!("notice child ended before metadata"),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => line.push(byte[0]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    std::thread::sleep(Duration::from_micros(50));
                }
                Err(error) => panic!("notice metadata: {error}"),
            }
        }
        let fields: Vec<u64> = std::str::from_utf8(&line)
            .unwrap()
            .split_whitespace()
            .map(|value| value.parse().unwrap())
            .collect();
        let fields: [u64; 4] = fields.try_into().unwrap();
        assert_eq!(fields[0], u64::from(self.process.id()));
        self.tid = Some(fields[1].try_into().unwrap());
        fields
    }

    pub fn capture(&self, module: &str, function: &str, case: &str) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let name = format!("{module}-{function}-{case}").replace("::", "-");
            std::fs::write(
                std::path::Path::new(&directory).join(format!("{name}.capture")),
                &self.trace,
            )
            .unwrap();
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        let _ = self.process.kill();
        if let Some(tid) = self.tid.filter(|_| !self.reaped_thread) {
            let _ = ptrace::request(api::PTRACE_CONT, tid, 0, libc::SIGKILL as usize);
            let mut status = 0;
            // SAFETY: tid is this object's ptraced child thread; status is writable.
            unsafe { libc::waitpid(tid, &mut status, libc::__WALL) };
        }
        let _ = self.process.wait();
        let mut stderr = String::new();
        if let Some(output) = self.process.stderr.as_mut() {
            let _ = output.read_to_string(&mut stderr);
        }
        eprint!("notice child failure: {stderr}");
    }
}
