use super::*;

impl Process {
    pub fn metadata(&mut self) -> io::Result<wire::Metadata> {
        let mut line = Vec::new();
        loop {
            self.check_deadline()?;
            let mut byte = [0];
            match self.metadata.read(&mut byte) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "native-control child exited before metadata",
                    ));
                }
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
                Err(error) => return Err(error),
            }
        }
        let metadata = wire::Metadata::parse(std::str::from_utf8(&line).unwrap());
        assert_eq!(metadata.pid, self.id());
        assert!(metadata.tid > 0 && metadata.tid != metadata.pid);
        let status = std::fs::read_to_string(format!(
            "/proc/{}/task/{}/status",
            metadata.pid, metadata.tid
        ))?;
        assert!(
            status
                .lines()
                .any(|line| line == format!("Tgid:\t{}", metadata.pid))
        );
        self.tid = Some(metadata.tid);
        self.log
            .push_str(&format!("authenticated_metadata={metadata:?}\n"));
        Ok(metadata)
    }

    pub fn wait_stop(&mut self) -> io::Result<i32> {
        let tid = self.tid.expect("authenticated child tid");
        loop {
            self.check_deadline()?;
            let mut status = 0;
            let result = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
            if result == tid {
                self.log
                    .push_str(&format!("wait tid={tid} status={status:#x}\n"));
                if libc::WIFSTOPPED(status) {
                    self.attached = true;
                    return Ok(libc::WSTOPSIG(status));
                }
                self.reaped = true;
                return Err(io::Error::other(format!(
                    "child ended instead of stopping: {status:#x}"
                )));
            }
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ECHILD) && !self.attached {
                    if let Some(status) = self.child.try_wait()? {
                        self.status = Some(status);
                        return Err(io::Error::other(format!(
                            "child exited before TRACEME stop: {status}"
                        )));
                    }
                } else if error.raw_os_error() != Some(libc::EINTR) {
                    return Err(error);
                }
            }
            std::thread::sleep(Duration::from_micros(50));
        }
    }
}
