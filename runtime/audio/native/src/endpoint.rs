use std::{
    ffi::{CStr, OsStr},
    fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
};

/// Holds an exclusive flock on the fixed PulseAudio socket directory.
///
/// The directory itself is intentionally kept across restarts so existing container decorfs bind
/// mounts keep the same host directory inode and revalidate the recreated `native` socket.
pub(crate) struct Endpoint {
    _lease: File,
}

impl Endpoint {
    pub(crate) fn reserve(path: &CStr) -> io::Result<Self> {
        let path = Path::new(OsStr::from_bytes(path.to_bytes()));
        if !path.is_absolute() || path.file_name() != Some(OsStr::new("native")) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        // PA copies into sockaddr_un.sun_path with strlcpy. Reject truncation before bind.
        if path.as_os_str().as_bytes().len() >= 108 {
            return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
        }
        let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let parent = directory.parent().ok_or(io::ErrorKind::InvalidInput)?;
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(parent)?;
        let file = Self::lock_directory(directory)?;
        // The app-private ancestor protects host access. A guest bind starts here, and
        // arbitrary guest UIDs require search permission on its root to reach the socket.
        file.set_permissions(Permissions::from_mode(0o755))?;
        let lease = Self { _lease: file };
        match fs::symlink_metadata(path) {
            Ok(stat) if stat.file_type().is_socket() => fs::remove_file(path)?,
            Ok(_) => return Err(io::Error::from_raw_os_error(libc::EEXIST)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(lease)
    }

    fn lock_directory(directory: &Path) -> io::Result<File> {
        loop {
            if let Err(error) = DirBuilder::new().mode(0o755).create(directory)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error);
            }
            let file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(directory)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::from_raw_os_error(libc::EADDRINUSE));
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
            if file.metadata()?.nlink() != 0 {
                return Ok(file);
            }
        }
    }
}
