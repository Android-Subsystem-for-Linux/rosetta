//! Sentry 交付的执行映像：一页只读文件，`EXECUTION_CONFIG` 处是建立时的配置。
//! 身份来自 FilesUpdated 的资源种类，不按文件名或字节推断。
use crate::execution::{EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE, ExecutionConfig};
use std::{io, os::fd::AsFd};
use zerocopy::FromBytes;

#[derive(Clone, Copy, Debug)]
pub struct ExecutionImage {
    pub config: ExecutionConfig,
}

impl ExecutionImage {
    pub fn import(file: impl AsFd) -> io::Result<Self> {
        let size = rustix::fs::fstat(&file)?.st_size;
        if size != EXECUTION_IMAGE_SIZE as i64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("execution image size={size}, expected {EXECUTION_IMAGE_SIZE}"),
            ));
        }
        let mut bytes = [0; size_of::<ExecutionConfig>()];
        let read = rustix::io::pread(&file, &mut bytes, EXECUTION_CONFIG as u64)?;
        if read != bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "execution image: read {read} of {} config bytes",
                    bytes.len()
                ),
            ));
        }
        let config = ExecutionConfig::read_from_bytes(&bytes).expect("config size");
        config
            .validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self { config })
    }
}
