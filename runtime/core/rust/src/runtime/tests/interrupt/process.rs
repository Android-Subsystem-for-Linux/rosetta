use super::*;
use std::{
    fs::File,
    process::{Child, ExitStatus},
};

mod cleanup;

pub(super) struct Process {
    child: Child,
    pub control: OwnedFd,
    metadata: File,
    pub tid: Option<i32>,
    tid_reaped: bool,
    attached: bool,
    main_status: Option<ExitStatus>,
    deadline: Instant,
    pub log: String,
    case: Case,
}

impl Process {
    pub fn spawn(case: Case) -> io::Result<Self> {
        let spawned = crate::runtime::tests::tracee_spawn::spawn(
            HELPER,
            (CHILD, &case.key()),
            "SHIM_NATIVE_INTERRUPT_PARENT",
            CONTROL,
            METADATA,
        )?;
        Ok(Self {
            child: spawned.child,
            control: spawned.control,
            metadata: spawned.metadata,
            tid: None,
            tid_reaped: false,
            attached: false,
            main_status: None,
            deadline: Instant::now() + Duration::from_secs(15),
            log: format!("case={case:?}\n"),
            case,
        })
    }

    pub fn id(&self) -> i32 {
        i32::try_from(self.child.id()).unwrap()
    }

    pub fn check_deadline(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "15-second owned tracee deadline",
            ))
        } else {
            Ok(())
        }
    }

    pub fn metadata(&mut self) -> io::Result<wire::Metadata> {
        let mut line = Vec::new();
        loop {
            self.check_deadline()?;
            let mut byte = [0u8];
            match self.metadata.read(&mut byte) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "helper exited before metadata",
                    ));
                }
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => {
                    line.push(byte[0]);
                    if line.len() > 4096 {
                        return Err(io::Error::other("oversized helper metadata"));
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    std::thread::sleep(Duration::from_micros(50))
                }
                Err(error) => return Err(error),
            }
        }
        let text = std::str::from_utf8(&line).unwrap();
        let fields: Vec<_> = text.split_whitespace().collect();
        if fields.len() >= 4 && fields[..2] == ["META", "2"] {
            let pid: i32 = fields[2].parse().unwrap();
            let tid: i32 = fields[3].parse().unwrap();
            assert_eq!(
                pid,
                self.id(),
                "only the actual spawned helper may be traced"
            );
            assert!(tid > 0 && tid != pid);
            let status = std::fs::read_to_string(format!("/proc/{pid}/task/{tid}/status"))?;
            let expected_tgid = format!("Tgid:\t{pid}");
            assert!(status.lines().any(|line| line == expected_tgid));
            self.tid = Some(tid);
        }
        let metadata = wire::Metadata::parse(text);
        assert_eq!(Some(metadata.tid), self.tid);
        self.log.push_str(&format!("metadata {metadata:?}\n"));
        Ok(metadata)
    }

    pub fn wait_stop(&mut self) -> io::Result<i32> {
        let tid = self.tid.expect("authenticated helper TID");
        loop {
            self.check_deadline()?;
            let mut status = 0;
            let got = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
            if got == tid {
                self.log
                    .push_str(&format!("wait tid={tid} raw_status={status:#x}\n"));
                if libc::WIFSTOPPED(status) {
                    self.attached = true;
                    return Ok(libc::WSTOPSIG(status));
                }
                self.tid_reaped = true;
                return Err(io::Error::other(format!(
                    "tracee ended instead of stopping: {status:#x}"
                )));
            }
            if got < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ECHILD) && !self.attached {
                    // Metadata precedes TRACEME: the worker is not yet a
                    // waitable ptrace child until that syscall commits.
                    if let Some(status) = self.child.try_wait()? {
                        self.main_status = Some(status);
                        return Err(io::Error::other(format!(
                            "helper exited before TRACEME stop: {status}"
                        )));
                    }
                } else if error.raw_os_error() != Some(libc::EINTR) {
                    return Err(error);
                }
            }
            std::thread::sleep(Duration::from_micros(50));
        }
    }

    pub fn capture(&self, outcome: &str) {
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let result = (|| -> io::Result<()> {
                let directory = std::path::Path::new(&directory);
                std::fs::create_dir_all(directory)?;
                let stem = format!("interrupt-{}-{}.trace", self.id(), self.case.file_tag());
                std::fs::write(
                    directory.join(stem),
                    format!("outcome={outcome}\n{}", self.log),
                )
            })();
            if let Err(error) = result {
                eprintln!("cannot archive owned interrupt trace: {error}");
            }
        }
    }
}
