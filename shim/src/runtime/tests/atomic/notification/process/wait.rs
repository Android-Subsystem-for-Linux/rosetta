use super::*;

impl Child {
    pub fn wait_stop(&mut self) -> i32 {
        let tid = self.tid.unwrap();
        loop {
            self.deadline();
            let mut status = 0;
            let waited = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
            if waited == tid {
                self.trace.push_str(&format!("wait={status:#x}\n"));
                if libc::WIFSTOPPED(status) {
                    return libc::WSTOPSIG(status);
                }
                self.reaped_thread = true;
                panic!("CAS child ended before selected notification: {status:#x}");
            }
            if waited < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINTR)
                    && error.raw_os_error() != Some(libc::ECHILD)
                {
                    panic!("CAS wait: {error}");
                }
                if let Some(status) = self.process.try_wait().unwrap() {
                    panic!("CAS child: {status}");
                }
            }
            std::thread::sleep(Duration::from_micros(50));
        }
    }

    pub fn finish(&mut self) {
        let mut exited = None;
        while !self.reaped_thread || exited.is_none() {
            self.deadline();
            if !self.reaped_thread {
                let mut status = 0;
                let result = unsafe {
                    libc::waitpid(self.tid.unwrap(), &mut status, libc::__WALL | libc::WNOHANG)
                };
                if result == self.tid.unwrap() {
                    assert!(
                        !libc::WIFSTOPPED(status),
                        "unexpected completion stop={status:#x}"
                    );
                    self.reaped_thread = true;
                } else if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::ECHILD) {
                        self.reaped_thread = true;
                    } else {
                        assert_eq!(error.raw_os_error(), Some(libc::EINTR));
                    }
                }
            }
            if exited.is_none() {
                exited = self.process.try_wait().unwrap();
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        let mut stderr = String::new();
        self.process
            .stderr
            .as_mut()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        self.trace.push_str(&stderr);
        self.complete = true;
        assert_eq!(exited.unwrap().code(), Some(73), "{}", self.trace);
        assert!(stderr.contains("CAS_NOTICE_OK"), "{}", self.trace);
        eprint!("{stderr}");
    }
}
