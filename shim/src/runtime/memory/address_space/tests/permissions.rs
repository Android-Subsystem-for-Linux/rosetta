use super::*;

#[test]
fn descriptor_rights_errors_keep_errno_old_bytes_and_a_usable_address_space() {
    for (mode, protection, flags, errno) in [
        (rustix::fs::OFlags::RDONLY, RW, SHARED, libc::EACCES),
        (
            rustix::fs::OFlags::WRONLY,
            libc::PROT_READ,
            PRIVATE,
            libc::EACCES,
        ),
        (
            rustix::fs::OFlags::PATH,
            libc::PROT_READ,
            PRIVATE,
            libc::EBADF,
        ),
    ] {
        let file = Fixture::opened(1, &[mode]).pop().unwrap();
        let mut space = Fixture::space(Fixture::table(file));
        let base = space.window_base().unwrap();
        Fixture::anonymous(&mut space, 0, PAGE, RW);
        Fixture::store(base, 0xac);
        Fixture::errno(
            unsafe { space.map(Fixture::arguments(0, PAGE, protection, flags, 0)) },
            errno,
        );
        assert_eq!(Fixture::entries(&space), vec![(0..PAGE, 0, RW)]);
        assert_eq!(Fixture::byte(base), 0xac);
        assert_eq!(Fixture::permissions(base).as_deref(), Some("rw-p"));
        Fixture::anonymous(&mut space, PAGE, PAGE, RW);
        Fixture::store(base + PAGE, 0x79);
        assert_eq!(Fixture::byte(base + PAGE), 0x79);
    }
    let mut space = Fixture::empty();
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    Fixture::errno(
        unsafe { space.map(Fixture::arguments(0, PAGE, libc::PROT_READ, PRIVATE, 0)) },
        libc::EBADF,
    );
    assert_eq!(Fixture::entries(&space), vec![(0..PAGE, 0, RW)]);
}

#[test]
fn a_readonly_descriptor_still_supports_private_copy_on_write() {
    let file = Fixture::opened(1, &[rustix::fs::OFlags::RDONLY])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let mut space = Fixture::space(Arc::clone(&table));
    let base = space.window_base().unwrap();
    unsafe { space.map(Fixture::arguments(0, PAGE, RW, PRIVATE, 0)) }.unwrap();
    Fixture::store(base + 23, 0x47);
    assert_eq!(Fixture::byte(base + 23), 0x47);
    let mut actual = vec![0; PAGE as usize];
    assert_eq!(
        rustix::io::pread(table.get(10).unwrap().file(), &mut actual, 0).unwrap(),
        PAGE as usize
    );
    assert_eq!(actual, vec![1; PAGE as usize]);
}

#[test]
fn protection_keeps_successful_prefix_before_readonly_shared_failure() {
    let file = Fixture::opened(1, &[rustix::fs::OFlags::RDONLY])
        .pop()
        .unwrap();
    let mut space = Fixture::space(Fixture::table(file));
    let base = space.window_base().unwrap();
    Fixture::anonymous(&mut space, 0, PAGE, libc::PROT_READ);
    unsafe { space.map(Fixture::arguments(PAGE, PAGE, libc::PROT_READ, SHARED, 0)) }.unwrap();
    Fixture::anonymous(&mut space, 2 * PAGE, PAGE, libc::PROT_READ);
    Fixture::errno(unsafe { space.protect(0, 3 * PAGE, RW) }, libc::EACCES);
    assert_eq!(
        Fixture::entries(&space),
        vec![
            (0..PAGE, 0, RW),
            (PAGE..2 * PAGE, 0, libc::PROT_READ),
            (2 * PAGE..3 * PAGE, 0, libc::PROT_READ)
        ]
    );
    assert_eq!(Fixture::permissions(base).as_deref(), Some("rw-p"));
    assert_eq!(Fixture::permissions(base + PAGE).as_deref(), Some("r--s"));
    assert_eq!(
        Fixture::permissions(base + 2 * PAGE).as_deref(),
        Some("r--p")
    );
    Fixture::store(base, 0x68);
    assert_eq!(Fixture::byte(base), 0x68);
    assert_eq!(Fixture::byte(base + PAGE), 1);
    assert_eq!(Fixture::byte(base + 2 * PAGE), 0);
}

#[test]
fn protection_keeps_successful_prefix_before_a_logical_hole() {
    let mut space = Fixture::empty();
    let base = space.window_base().unwrap();
    Fixture::anonymous(&mut space, 0, PAGE, libc::PROT_READ);
    Fixture::anonymous(&mut space, 2 * PAGE, PAGE, libc::PROT_READ);
    Fixture::errno(unsafe { space.protect(0, 3 * PAGE, RW) }, libc::ENOMEM);
    assert_eq!(
        Fixture::entries(&space),
        vec![(0..PAGE, 0, RW), (2 * PAGE..3 * PAGE, 0, libc::PROT_READ)]
    );
    assert!(space.mapping(PAGE).unwrap().is_none());
    assert_eq!(Fixture::permissions(base).as_deref(), Some("rw-p"));
    assert_eq!(Fixture::permissions(base + PAGE).as_deref(), Some("---p"));
    assert_eq!(
        Fixture::permissions(base + 2 * PAGE).as_deref(),
        Some("r--p")
    );
    Fixture::store(base + 3, 0x52);
    assert_eq!(Fixture::byte(base + 3), 0x52);
    unsafe { space.protect(0, PAGE, libc::PROT_READ | libc::PROT_EXEC) }.unwrap();
    assert_eq!(
        space.mapping(0).unwrap().unwrap().protection,
        libc::PROT_READ | libc::PROT_EXEC
    );
    assert_eq!(Fixture::permissions(base).as_deref(), Some("r--p"));
}

#[test]
fn validation_before_map_fixed_does_not_destroy_existing_bytes() {
    let mut space = Fixture::empty();
    let base = space.window_base().unwrap();
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    Fixture::store(base + 7, 0x91);
    for (flags, offset) in [
        (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, 0),
        (PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_GROWSDOWN, 0),
        (PRIVATE | libc::MAP_ANONYMOUS, 1),
    ] {
        Fixture::errno(
            unsafe { space.map(Fixture::arguments(0, PAGE, RW, flags, offset)) },
            libc::EINVAL,
        );
        assert_eq!(Fixture::byte(base + 7), 0x91);
        assert_eq!(Fixture::entries(&space), vec![(0..PAGE, 0, RW)]);
    }
    Fixture::errno(unsafe { space.protect(0, PAGE, i32::MIN) }, libc::EINVAL);
    assert_eq!(Fixture::byte(base + 7), 0x91);
}
