use std::{
    collections::BTreeSet,
    io,
    os::fd::{FromRawFd, OwnedFd},
};

/// 接管每个独特的合法数字一次；错误输入也释放已移交的副本。
pub(super) fn take(raw: Vec<i32>) -> io::Result<Vec<OwnedFd>> {
    let mut seen = BTreeSet::new();
    let mut owned = Vec::with_capacity(raw.len());
    let mut invalid = false;
    for fd in raw {
        if fd < 0 || !seen.insert(fd) {
            invalid = true;
        } else {
            owned.push(unsafe { OwnedFd::from_raw_fd(fd) });
        }
    }
    if invalid {
        Err(io::Error::from_raw_os_error(libc::EINVAL))
    } else {
        Ok(owned)
    }
}
