use rustix::fs::OFlags;
use std::{
    io,
    os::fd::OwnedFd,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_RESOURCE_ID: AtomicU64 = AtomicU64::new(1);

pub struct FileResource {
    id: u64,
    file: Arc<OwnedFd>,
    /// 内容别名使用 dev/inode；同一 inode 的不同打开描述仍是不同资源。
    identity: (u64, u64),
    /// 只保存打开描述不可变的访问模式和 O_PATH，不保存 F_SETFL 状态或 seals。
    access_mode: OFlags,
    execution: Option<super::ExecutionImage>,
}

impl FileResource {
    pub(super) fn new(file: Arc<OwnedFd>, kind: i32) -> io::Result<Self> {
        let stat = rustix::fs::fstat(&file)?;
        let flags = rustix::fs::fcntl_getfl(&file)?;
        let mode = flags & OFlags::ACCMODE;
        if mode != OFlags::RDONLY && mode != OFlags::WRONLY && mode != OFlags::RDWR {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let execution = match crate::bootstrap::DescriptorKind::try_from(kind) {
            Ok(crate::bootstrap::DescriptorKind::Unspecified) => None,
            Ok(crate::bootstrap::DescriptorKind::ExecutionImage) => {
                Some(super::ExecutionImage::import(&file)?)
            }
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown mapping resource kind={kind}"),
                ));
            }
        };
        Ok(Self {
            id: NEXT_RESOURCE_ID.fetch_add(1, Ordering::Relaxed),
            file,
            identity: (stat.st_dev as u64, stat.st_ino as u64),
            access_mode: flags & (OFlags::ACCMODE | OFlags::PATH),
            execution,
        })
    }

    /// 进程内单调唯一的打开描述编号，避免 FD 复用或同 inode 不同打开模式混用 AliasKey。
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn execution(&self) -> Option<&super::ExecutionImage> {
        self.execution.as_ref()
    }

    pub fn file(&self) -> &Arc<OwnedFd> {
        &self.file
    }

    pub fn identity(&self) -> (u64, u64) {
        self.identity
    }

    pub fn path_only(&self) -> bool {
        self.access_mode.contains(OFlags::PATH)
    }

    /// 打开描述允许读取。O_PATH 的 O_ACCMODE 为零，但不能用于文件映射。
    pub fn readable(&self) -> bool {
        self.access_mode == OFlags::RDONLY || self.access_mode == OFlags::RDWR
    }

    /// 打开描述允许写入；不承诺当前 seals、文件系统或映射参数允许写映射。
    pub fn writable(&self) -> bool {
        self.access_mode == OFlags::WRONLY || self.access_mode == OFlags::RDWR
    }
}
