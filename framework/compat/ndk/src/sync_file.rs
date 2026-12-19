//! Linux kernel `sync_file` FD inspection and merging backed by bindgen `<linux/sync_file.h>`.

use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::all,
    reason = "bindgen output from NDK <linux/sync_file.h>"
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/sync_file_sys.rs"));
}

/// Returns `true` iff `fd` is a real Linux kernel `sync_file` descriptor (`SYNC_IOC_FILE_INFO`).
pub fn is_sync_file_fd(fd: BorrowedFd<'_>) -> bool {
    let mut info = sys::sync_file_info::default();
    // SAFETY: `fd` is a valid open descriptor and `info` matches Linux `struct sync_file_info`.
    unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            sys::ASL_SYNC_IOC_FILE_INFO as libc::Ioctl,
            &mut info,
        ) == 0
    }
}

/// Merges two Linux `sync_file` FDs via `SYNC_IOC_MERGE`, returning `None` if either FD is not a
/// `sync_file` or the kernel rejects the merge.
pub fn merge_sync_file_fds(
    first: BorrowedFd<'_>,
    second: BorrowedFd<'_>,
    label: &[u8],
) -> Option<OwnedFd> {
    let mut data = sys::sync_merge_data {
        fd2: second.as_raw_fd(),
        fence: -1,
        ..Default::default()
    };
    let copy_len = label.len().min(data.name.len().saturating_sub(1));
    for (dst, &src) in data.name.iter_mut().zip(&label[..copy_len]) {
        *dst = src as libc::c_char;
    }
    // SAFETY: `first` and `second` are valid open FDs and `data` matches Linux `struct sync_merge_data`.
    let rc = unsafe {
        libc::ioctl(
            first.as_raw_fd(),
            sys::ASL_SYNC_IOC_MERGE as libc::Ioctl,
            &mut data,
        )
    };
    if rc == 0 && data.fence >= 0 {
        // SAFETY: `SYNC_IOC_MERGE` created a new owned file descriptor in `data.fence`.
        Some(unsafe { OwnedFd::from_raw_fd(data.fence) })
    } else {
        None
    }
}
