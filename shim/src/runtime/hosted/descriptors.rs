use std::{
    collections::BTreeSet,
    io,
    os::fd::{FromRawFd, OwnedFd},
};

/// 接管每个独特的合法数字一次并设置 CLOEXEC；错误输入也释放已移交的副本。
pub(super) fn take(raw: Vec<i32>) -> io::Result<Vec<OwnedFd>> {
    let mut seen = BTreeSet::new();
    let mut owned = Vec::with_capacity(raw.len());
    let mut invalid = false;
    for fd in raw {
        if fd < 0 || !seen.insert(fd) {
            invalid = true;
        } else {
            // SAFETY: UniFFI 按约定移交 FD 所有权；seen 排除本批重复，不会双重关闭。
            let descriptor = unsafe { OwnedFd::from_raw_fd(fd) };
            rustix::io::fcntl_setfd(&descriptor, rustix::io::FdFlags::CLOEXEC)?;
            owned.push(descriptor);
        }
    }
    if invalid {
        Err(io::Error::from_raw_os_error(libc::EINVAL))
    } else {
        Ok(owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::IntoRawFd;

    #[test]
    fn ownership_transfer_sets_cloexec_without_requiring_the_sender_to_set_it() {
        let (reader, _writer) = rustix::pipe::pipe().unwrap();
        rustix::io::fcntl_setfd(&reader, rustix::io::FdFlags::empty()).unwrap();
        let descriptors = take(vec![reader.into_raw_fd()]).unwrap();
        assert!(
            rustix::io::fcntl_getfd(&descriptors[0])
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
    }
}
