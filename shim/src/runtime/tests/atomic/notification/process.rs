//! 只拥有本次通知探针的子进程、控制写端和元数据读端。
mod wait;
use super::*;
use std::{
    fs::File,
    os::unix::process::CommandExt,
    process::{Child as Process, Command, Stdio},
};

pub(super) struct Child {
    process: Process,
    pub writer: OwnedFd,
    metadata: File,
    pub tid: Option<i32>,
    pub deadline: Instant,
    pub trace: String,
    reaped_thread: bool,
    complete: bool,
}

impl Child {
    pub fn new(variant: u8) -> Self {
        let pair = || {
            let mut fds = [-1; 2];
            assert_eq!(
                unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
                0
            );
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
        };
        let (reader, writer) = pair();
        let (metadata, output) = pair();
        let passed_reader = rustix::io::fcntl_dupfd_cloexec(&reader, 200).unwrap();
        let passed_output = rustix::io::fcntl_dupfd_cloexec(&output, 200).unwrap();
        let input_fd = passed_reader.as_raw_fd();
        let output_fd = passed_output.as_raw_fd();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                HELPER,
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, variant.to_string())
            .env("SHIM_CAS_NOTICE_PARENT", std::process::id().to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(input_fd, CONTROL) < 0 || libc::dup2(output_fd, METADATA) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let process = command.spawn().unwrap();
        Self {
            process,
            writer,
            metadata: File::from(metadata),
            tid: None,
            deadline: Instant::now() + Duration::from_secs(30),
            trace: format!("variant={variant}\n"),
            reaped_thread: false,
            complete: false,
        }
    }

    pub fn deadline(&self) {
        assert!(
            Instant::now() < self.deadline,
            "CAS trace deadline: {}",
            self.trace
        );
    }

    pub fn metadata(&mut self) -> [u64; 4] {
        let mut line = Vec::new();
        loop {
            self.deadline();
            let mut byte = [0];
            match self.metadata.read(&mut byte) {
                Ok(0) => panic!("CAS child ended before metadata"),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => line.push(byte[0]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    std::thread::sleep(Duration::from_micros(50))
                }
                Err(error) => panic!("CAS metadata: {error}"),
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

    pub fn capture(&self, variant: u8) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            std::fs::write(
                std::path::Path::new(&directory).join(format!("cas-notice-{variant}.capture")),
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
            unsafe {
                libc::waitpid(tid, &mut status, libc::__WALL);
            }
        }
        let _ = self.process.wait();
        let mut stderr = String::new();
        if let Some(output) = self.process.stderr.as_mut() {
            let _ = output.read_to_string(&mut stderr);
        }
        eprint!("CAS notification child failure: {stderr}");
    }
}
