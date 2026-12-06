//! 压力输入只改变当前独立 peer 进程的真实 FD 与 RLIMIT_NOFILE。

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use std::{fs::File, io};

pub(super) struct DescriptorPressure {
    original: Rlimit,
    files: Vec<File>,
}

impl DescriptorPressure {
    pub(super) fn new() -> Self {
        Self {
            original: getrlimit(Resource::Nofile),
            files: Vec::new(),
        }
    }

    pub(super) fn limit(&self, current: u64) -> io::Result<()> {
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(current),
                maximum: self.original.maximum,
            },
        )?;
        Ok(())
    }

    pub(super) fn set_count(&mut self, count: usize) -> io::Result<()> {
        self.files.truncate(count);
        while self.files.len() < count {
            self.files.push(File::open("/dev/null")?);
        }
        Ok(())
    }

    pub(super) fn fill(&mut self) -> io::Result<()> {
        loop {
            match File::open("/dev/null") {
                Ok(file) => self.files.push(file),
                Err(error) if error.raw_os_error() == Some(libc::EMFILE) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn restore(&mut self) -> io::Result<()> {
        setrlimit(Resource::Nofile, self.original)?;
        self.files.clear();
        Ok(())
    }
}
