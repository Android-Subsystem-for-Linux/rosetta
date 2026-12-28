use super::*;

#[test]
fn guest_and_high_stub_have_independent_real_projections_and_strip_native_exec() {
    let mut space = Fixture::empty();
    let h = Fixture::host_page();
    let base = space.window_base().unwrap();
    let stub = space.host_address(STUB, 2 * h).unwrap();
    assert_eq!(space.capacity().unwrap(), CAPACITY);
    assert_eq!(space.host_address(PAGE + 7, 3).unwrap(), base + PAGE + 7);
    assert_eq!(space.host_address(STUB + h + 7, 3).unwrap(), stub + h + 7);
    assert_ne!(stub, base + STUB);
    Fixture::anonymous(&mut space, PAGE, PAGE, RW | libc::PROT_EXEC);
    Fixture::anonymous(&mut space, STUB, h, RW | libc::PROT_EXEC);
    Fixture::store(space.guest_host_va(PAGE), 0x47);
    Fixture::store(stub, 0x83);
    assert_eq!(Fixture::byte(space.guest_host_va(PAGE)), 0x47);
    assert_eq!(Fixture::byte(stub), 0x83);
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("rw-p")
    );
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("rw-p"));
    assert_eq!(
        space.mapping(PAGE).unwrap().unwrap().protection,
        RW | libc::PROT_EXEC
    );
    assert_eq!(space.mapping(STUB).unwrap().unwrap().range, STUB..STUB + h);
    unsafe { space.protect(STUB, h, libc::PROT_READ | libc::PROT_EXEC) }.unwrap();
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("r--p"));
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("rw-p")
    );
    assert_eq!(Fixture::byte(stub), 0x83);
    assert_eq!(
        space.mapping(STUB).unwrap().unwrap().protection,
        libc::PROT_READ | libc::PROT_EXEC
    );
    for address in [base - h, base + CAPACITY, stub - h, stub + 2 * h] {
        assert_eq!(Fixture::permissions(address).as_deref(), Some("---p"));
    }
}

#[test]
fn clipping_unmap_removes_only_intersections_across_the_logical_gap() {
    let mut space = Fixture::empty();
    let h = Fixture::host_page();
    let base = space.window_base().unwrap();
    let stub = space.host_address(STUB, 2 * h).unwrap();
    Fixture::anonymous(&mut space, 0, CAPACITY, RW);
    Fixture::anonymous(&mut space, STUB, 2 * h, RW);
    Fixture::store(space.guest_host_va(0), 0x37);
    Fixture::store(stub + h, 0x75);
    unsafe { space.unmap(PAGE, STUB + h - PAGE).unwrap() };
    assert_eq!(
        Fixture::entries(&space),
        vec![(0..PAGE, 0, RW), (STUB + h..STUB + 2 * h, h, RW)]
    );
    assert_eq!(Fixture::byte(space.guest_host_va(0)), 0x37);
    assert_eq!(Fixture::byte(stub + h), 0x75);
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("---p")
    );
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("---p"));
    unsafe { space.unmap(0, STUB + 3 * h).unwrap() };
    assert!(space.mappings().unwrap().next().is_none());
    assert_eq!(space.window_base().unwrap(), base);
    assert_eq!(space.host_address(STUB, h).unwrap(), stub);
    for address in [base - h, base, base + CAPACITY, stub, stub + 2 * h] {
        assert_eq!(Fixture::permissions(address).as_deref(), Some("---p"));
    }
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    Fixture::anonymous(&mut space, STUB, h, RW);
    assert_eq!(Fixture::byte(space.guest_host_va(0)), 0);
    assert_eq!(Fixture::byte(stub), 0);
}

#[test]
fn a_range_crossing_the_guest_window_preserves_existing_memory() {
    let mut space = Fixture::empty();
    Fixture::anonymous(&mut space, CAPACITY - PAGE, PAGE, RW);
    Fixture::store(space.guest_host_va(CAPACITY - PAGE), 0x9a);
    let flags = PRIVATE | libc::MAP_ANONYMOUS;
    Fixture::errno(
        unsafe { space.map(Fixture::arguments(CAPACITY - PAGE, 2 * PAGE, RW, flags, 0)) },
        libc::ENOMEM,
    );
    assert_eq!(Fixture::byte(space.guest_host_va(CAPACITY - PAGE)), 0x9a);
    assert_eq!(
        Fixture::entries(&space),
        vec![(CAPACITY - PAGE..CAPACITY, 0, RW)]
    );
}
