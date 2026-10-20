//! 同一监测器的原生 FD 清点；复用目录和固定缓冲，不申请新的 FD。

use super::{PressureMonitor, Snapshot, io};

impl PressureMonitor {
    pub(super) fn sample(&mut self) -> io::Result<Snapshot> {
        let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile)
            .current
            .unwrap_or(i32::MAX as u64)
            .min(i32::MAX as u64);
        rustix::fs::seek(&self.directory, rustix::fs::SeekFrom::Start(0))?;
        let mut directory = rustix::fs::RawDir::new(&self.directory, &mut self.buffer);
        let mut count = 0;
        while let Some(entry) = directory.next() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            };
            if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
                count += 1;
            }
        }
        Ok(Snapshot {
            soft_limit: limit as u32,
            open_count: count,
        })
    }
}
