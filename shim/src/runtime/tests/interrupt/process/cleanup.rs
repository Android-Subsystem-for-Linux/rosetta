use super::*;

impl Process {
    pub fn finish(&mut self) -> io::Result<()> {
        loop {
            self.check_deadline()?;
            self.reap_once()?;
            if self.main_status.is_some() && self.tid_reaped {
                break;
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        let stdout = Self::output(self.child.stdout.take());
        let stderr = Self::output(self.child.stderr.take());
        self.log.push_str(&format!(
            "child stdout:\n{stdout}\nchild stderr:\n{stderr}\n"
        ));
        self.log
            .push_str("all_owned_threads_and_process_reaped=true\n");
        let status = self.main_status.unwrap();
        if status.code() != Some(73) || !stderr.contains("INTERRUPT_CHILD_OK") {
            return Err(io::Error::other(format!(
                "helper status={status}; stdout={stdout}; stderr={stderr}"
            )));
        }
        Ok(())
    }

    fn output(reader: Option<impl Read>) -> String {
        let mut bytes = Vec::new();
        if let Some(mut reader) = reader {
            let _ = reader.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn reap_once(&mut self) -> io::Result<()> {
        if let Some(tid) = self.tid.filter(|_| !self.tid_reaped) {
            let mut status = 0;
            let got = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
            if got == tid {
                self.log
                    .push_str(&format!("reap tid={tid} raw_status={status:#x}\n"));
                if libc::WIFSTOPPED(status) {
                    return Err(io::Error::other(format!(
                        "unexpected helper stop during completion: {}",
                        libc::WSTOPSIG(status)
                    )));
                }
                self.tid_reaped = true;
            } else if got < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ECHILD) {
                    self.tid_reaped = true;
                } else if error.raw_os_error() != Some(libc::EINTR) {
                    return Err(error);
                }
            }
        }
        if self.main_status.is_none()
            && let Some(status) = self.child.try_wait()?
        {
            self.log
                .push_str(&format!("reap tgid={} status={status}\n", self.id()));
            self.main_status = Some(status);
        }
        Ok(())
    }

    pub fn terminate(&mut self) -> io::Result<()> {
        // Never signal a number after its main process has already been reaped.
        if self.main_status.is_none()
            && let Err(error) = self.child.kill()
            && error.raw_os_error() != Some(libc::ESRCH)
        {
            return Err(error);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.main_status.is_none() || !self.tid_reaped {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "owned helper kill/reap deadline",
                ));
            }
            if let Some(tid) = self.tid.filter(|_| !self.tid_reaped) {
                let mut status = 0;
                let got = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
                if got == tid {
                    self.log
                        .push_str(&format!("cleanup verified tid={tid} status={status:#x}\n"));
                    if libc::WIFSTOPPED(status) {
                        crate::runtime::tests::ptrace::request(
                            linux_raw_sys::ptrace::PTRACE_CONT,
                            tid,
                            0,
                            libc::SIGKILL as usize,
                        )?;
                    } else {
                        self.tid_reaped = true;
                    }
                } else if got < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
                {
                    self.tid_reaped = true;
                }
            } else {
                self.tid_reaped = true;
            }
            if self.main_status.is_none() {
                self.main_status = self.child.try_wait()?;
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        self.log
            .push_str("all_owned_threads_and_process_reaped=true\n");
        let stdout = Self::output(self.child.stdout.take());
        let stderr = Self::output(self.child.stderr.take());
        self.log.push_str(&format!(
            "cleanup stdout:\n{stdout}\ncleanup stderr:\n{stderr}\n"
        ));
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.main_status.is_none() || !self.tid_reaped {
            if let Err(error) = self.terminate() {
                eprintln!(
                    "owned interrupt helper cleanup failed: {error}; {}",
                    self.log
                );
            }
            self.capture("failed_or_unreached_cleanup");
        }
    }
}
