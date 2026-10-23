use super::*;

impl Process {
    fn reap(&mut self, killing: bool) -> io::Result<()> {
        if let Some(tid) = self.tid.filter(|_| !self.reaped) {
            let mut status = 0;
            let result = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
            if result == tid {
                self.log
                    .push_str(&format!("reap tid={tid} status={status:#x}\n"));
                if libc::WIFSTOPPED(status) {
                    if killing {
                        ptrace::request(api::PTRACE_CONT, tid, 0, libc::SIGKILL as usize)?;
                    } else {
                        return Err(io::Error::other(format!(
                            "unexpected completion stop {status:#x}"
                        )));
                    }
                } else {
                    self.reaped = true;
                }
            } else if result < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ECHILD) {
                    self.reaped = true;
                } else if error.raw_os_error() != Some(libc::EINTR) {
                    return Err(error);
                }
            }
        } else if self.tid.is_none() {
            self.reaped = true;
        }
        if self.status.is_none() {
            self.status = self.child.try_wait()?;
        }
        Ok(())
    }

    fn output(&mut self) -> (String, String) {
        let read = |reader: Option<&mut dyn Read>| {
            let mut bytes = Vec::new();
            if let Some(reader) = reader {
                reader.read_to_end(&mut bytes).unwrap();
            }
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let stdout = read(
            self.child
                .stdout
                .as_mut()
                .map(|stream| stream as &mut dyn Read),
        );
        let stderr = read(
            self.child
                .stderr
                .as_mut()
                .map(|stream| stream as &mut dyn Read),
        );
        self.log.push_str(&format!(
            "stdout:\n{stdout}\nstderr:\n{stderr}\nall_owned_threads_and_process_reaped=true\n"
        ));
        (stdout, stderr)
    }

    pub fn finish(&mut self) -> io::Result<()> {
        while self.status.is_none() || !self.reaped {
            self.check_deadline()?;
            self.reap(false)?;
            std::thread::sleep(Duration::from_micros(50));
        }
        let (stdout, stderr) = self.output();
        let status = self.status.unwrap();
        if status.code() != Some(73) || !stderr.contains("NATIVE_CONTROL_CHILD_OK") {
            return Err(io::Error::other(format!(
                "child={status}; {stdout}; {stderr}"
            )));
        }
        Ok(())
    }

    pub fn terminate(&mut self) -> io::Result<()> {
        if self.status.is_none()
            && let Err(error) = self.child.kill()
            && error.raw_os_error() != Some(libc::ESRCH)
        {
            return Err(error);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.status.is_none() || !self.reaped {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "owned native-control kill/reap deadline",
                ));
            }
            self.reap(true)?;
            std::thread::sleep(Duration::from_micros(50));
        }
        self.output();
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.status.is_none() || !self.reaped {
            if let Err(error) = self.terminate() {
                eprintln!("native-control cleanup failed: {error}; {}", self.log);
            }
            self.capture("failed_or_unreached_cleanup");
        }
    }
}
