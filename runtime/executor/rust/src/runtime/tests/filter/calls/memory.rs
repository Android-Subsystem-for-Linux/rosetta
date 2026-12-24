use super::*;

impl Call {
    pub fn self_copy() {
        let source: [u8; 64] = std::array::from_fn(|index| (index * 7 + 3) as u8);
        let mut copied = [0u8; 64];
        let local = libc::iovec {
            iov_base: copied.as_mut_ptr().cast(),
            iov_len: copied.len(),
        };
        let remote = libc::iovec {
            iov_base: source.as_ptr().cast_mut().cast(),
            iov_len: source.len(),
        };
        let result = Self::invoke(
            libc::SYS_process_vm_readv,
            [
                Self::process(),
                (&local as *const libc::iovec) as u64,
                1,
                (&remote as *const libc::iovec) as u64,
                1,
                0,
            ],
        );
        result.success(source.len() as libc::c_long);
        assert_eq!(copied, source);
        eprintln!("thread-filter self readv copied={} bytes", copied.len());
    }
}
