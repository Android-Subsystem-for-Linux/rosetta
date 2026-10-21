use super::*;

#[test]
fn guest_and_high_stub_have_independent_real_projections_and_strip_native_exec() {
    let mut space = Fixture::empty();
    let base = space.window_base().unwrap();
    let stub = space.host_address(STUB, 2 * PAGE).unwrap();
    assert_eq!(space.capacity().unwrap(), CAPACITY);
    assert_eq!(space.host_address(PAGE + 7, 3).unwrap(), base + PAGE + 7);
    assert_eq!(
        space.host_address(STUB + PAGE + 7, 3).unwrap(),
        stub + PAGE + 7
    );
    assert_ne!(stub, base + STUB);
    Fixture::anonymous(&mut space, PAGE, PAGE, RW | libc::PROT_EXEC);
    Fixture::anonymous(&mut space, STUB, PAGE, RW);
    Fixture::store(base + PAGE, 0x47);
    Fixture::store(stub, 0x83);
    assert_eq!(Fixture::byte(base + PAGE), 0x47);
    assert_eq!(Fixture::byte(stub), 0x83);
    assert_eq!(Fixture::permissions(base + PAGE).as_deref(), Some("rw-p"));
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("rw-p"));
    assert_eq!(
        space.mapping(PAGE).unwrap().unwrap().protection,
        RW | libc::PROT_EXEC
    );
    assert_eq!(
        space.mapping(STUB).unwrap().unwrap().range,
        STUB..STUB + PAGE
    );
    unsafe { space.protect(STUB, PAGE, libc::PROT_READ | libc::PROT_EXEC) }.unwrap();
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("r--p"));
    assert_eq!(Fixture::permissions(base + PAGE).as_deref(), Some("rw-p"));
    assert_eq!(Fixture::byte(stub), 0x83);
    assert_eq!(
        space.mapping(STUB).unwrap().unwrap().protection,
        libc::PROT_READ | libc::PROT_EXEC
    );
    for address in [base - PAGE, base + CAPACITY, stub - PAGE, stub + 2 * PAGE] {
        assert_eq!(Fixture::permissions(address).as_deref(), Some("---p"));
    }
}

#[test]
fn clipping_unmap_removes_only_intersections_across_the_logical_gap() {
    let mut space = Fixture::empty();
    let base = space.window_base().unwrap();
    let stub = space.host_address(STUB, 2 * PAGE).unwrap();
    Fixture::anonymous(&mut space, 0, CAPACITY, RW);
    Fixture::anonymous(&mut space, STUB, 2 * PAGE, RW);
    Fixture::store(base, 0x37);
    Fixture::store(stub + PAGE, 0x75);
    unsafe { space.unmap(PAGE, STUB).unwrap() };
    assert_eq!(
        Fixture::entries(&space),
        vec![(0..PAGE, 0, RW), (STUB + PAGE..STUB + 2 * PAGE, PAGE, RW)]
    );
    assert_eq!(Fixture::byte(base), 0x37);
    assert_eq!(Fixture::byte(stub + PAGE), 0x75);
    assert_eq!(Fixture::permissions(base + PAGE).as_deref(), Some("---p"));
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("---p"));
    unsafe { space.unmap(0, STUB + 3 * PAGE).unwrap() };
    assert!(space.mappings().unwrap().next().is_none());
    assert_eq!(space.window_base().unwrap(), base);
    assert_eq!(space.host_address(STUB, PAGE).unwrap(), stub);
    for address in [base - PAGE, base, base + CAPACITY, stub, stub + 2 * PAGE] {
        assert_eq!(Fixture::permissions(address).as_deref(), Some("---p"));
    }
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    Fixture::anonymous(&mut space, STUB, PAGE, RW);
    assert_eq!(Fixture::byte(base), 0);
    assert_eq!(Fixture::byte(stub), 0);
}

#[test]
fn invalid_geometry_and_cross_projection_operations_preserve_existing_memory() {
    for (capacity, stub) in [
        (0, STUB..STUB + PAGE),
        (4095, STUB..STUB + PAGE),
        (4096, 0..PAGE),
        (4096, STUB..STUB),
        (4096, STUB + 1..STUB + PAGE),
    ] {
        assert_eq!(
            AddressSpace::new(capacity, stub, Arc::new(Table::default()))
                .err()
                .unwrap()
                .raw_os_error(),
            Some(libc::EINVAL)
        );
    }
    let mut space = Fixture::empty();
    let base = space.window_base().unwrap();
    Fixture::anonymous(&mut space, CAPACITY - PAGE, PAGE, RW);
    Fixture::store(base + CAPACITY - PAGE, 0x9a);
    for (start, length, errno) in [
        (CAPACITY - PAGE, 2 * PAGE, libc::ENOMEM),
        (CAPACITY, STUB - CAPACITY + PAGE, libc::ENOMEM),
        (STUB + PAGE, 2 * PAGE, libc::ENOMEM),
        (u64::MAX - PAGE + 1, 2 * PAGE, libc::EOVERFLOW),
        (0, 0, libc::EINVAL),
        (1, PAGE, libc::EINVAL),
    ] {
        Fixture::errno(
            unsafe {
                space.map(Fixture::arguments(
                    start,
                    length,
                    RW,
                    PRIVATE | libc::MAP_ANONYMOUS,
                    0,
                ))
            },
            errno,
        );
        Fixture::errno(
            unsafe { space.protect(start, length, libc::PROT_READ) },
            errno,
        );
        assert_eq!(Fixture::byte(base + CAPACITY - PAGE), 0x9a);
    }
    assert_eq!(
        Fixture::entries(&space),
        vec![(CAPACITY - PAGE..CAPACITY, 0, RW)]
    );
}
