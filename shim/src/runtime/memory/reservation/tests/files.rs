use super::*;

#[test]
fn file_offset_shared_and_private_mappings_keep_real_kernel_semantics() {
    let file = Fixture::file(3);
    let mut reservation = Fixture::reservation(2);
    let page = reservation.page_size();
    let base = reservation.base();
    assert_eq!(rustix::io::pwrite(&file, b"first", 0).unwrap(), 5);
    assert_eq!(
        rustix::io::pwrite(&file, b"second", page as u64).unwrap(),
        6
    );
    Fixture::must_succeed(unsafe {
        reservation.replace(
            0,
            page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_FIXED | libc::MAP_SHARED,
            Some(file.as_fd()),
            page as u64,
        )
    });
    Fixture::must_succeed(unsafe {
        reservation.replace(
            page,
            page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_FIXED | libc::MAP_PRIVATE,
            Some(file.as_fd()),
            0,
        )
    });
    for (offset, value) in b"second".iter().enumerate() {
        assert_eq!(Fixture::read(base, offset), *value);
    }
    for (offset, value) in b"first".iter().enumerate() {
        assert_eq!(Fixture::read(base, page + offset), *value);
    }
    Fixture::write(base, 0, b'S');
    Fixture::write(base, page, b'F');
    let mut byte = [0];
    assert_eq!(rustix::io::pread(&file, &mut byte, page as u64).unwrap(), 1);
    assert_eq!(byte[0], b'S');
    assert_eq!(rustix::io::pread(&file, &mut byte, 0).unwrap(), 1);
    assert_eq!(byte[0], b'f');
    assert_eq!(Fixture::permissions(base).as_deref(), Some("rw-s"));
    assert_eq!(
        Fixture::permissions(base + page as u64).as_deref(),
        Some("rw-p")
    );
    Fixture::guarded(&reservation);
    // mmap 的内核引用独立于传入的借用 FD；关闭调用方 FD 不撤销映射。
    drop(file);
    assert_eq!(Fixture::read(base, 0), b'S');
    assert_eq!(Fixture::read(base, page), b'F');
}
