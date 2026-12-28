use super::*;

#[test]
fn valid_pins_are_idempotent_exact_and_leave_half_open_neighbors_editable() {
    let mut space = Fixture::protocol_space(Arc::new(Table::default()));
    let h = Fixture::host_page();
    let cap = Fixture::protocol_capacity();
    let guest = space.window_base().unwrap();
    let stub = space.host_address(STUB, cap).unwrap();
    Fixture::anonymous(&mut space, 0, h, RW);
    Fixture::anonymous(&mut space, STUB, cap, RW);
    let guest_bytes = Fixture::protocol_fill_page(guest, 0x17);
    let pages: Vec<_> = (0..6)
        .map(|index| Fixture::protocol_fill_page(stub + index * h, 0x31 + index as u8))
        .collect();
    // 真实权限分裂后，pin必须能连续跨三条mapping而不扩大到邻页。
    unsafe { space.protect(STUB + 2 * h, h, libc::PROT_READ) }.unwrap();
    space
        .pin_protocol(&[STUB + 3 * h..STUB + 4 * h, STUB + h..STUB + 3 * h])
        .unwrap();
    let after = Fixture::protocol_rows(&space);
    let complete = STUB + h..STUB + 4 * h;
    space.pin_protocol(std::slice::from_ref(&complete)).unwrap();
    assert_eq!(Fixture::protocol_rows(&space), after);
    space
        .pin_protocol(&[STUB + 2 * h..STUB + 3 * h, complete])
        .unwrap();
    assert_eq!(Fixture::protocol_rows(&space), after);
    for (index, page) in pages.iter().enumerate().take(4).skip(1) {
        let offset = index as u64 * h;
        let mapping = space.mapping(STUB + offset).unwrap().unwrap();
        assert_eq!(mapping.offset + STUB + offset - mapping.range.start, offset);
        assert!(mapping.resource.is_none());
        assert_eq!(mapping.flags, PRIVATE | libc::MAP_ANONYMOUS);
        let protection = mapping.protection;
        Fixture::protocol_page(
            stub + offset,
            page,
            if index == 2 { "r--p" } else { "rw-p" },
        );
        Fixture::errno(
            unsafe { space.protect(STUB + offset, h, protection) },
            libc::EBUSY,
        );
    }
    unsafe { space.protect(STUB, h, libc::PROT_READ) }.unwrap();
    Fixture::protocol_page(stub, &pages[0], "r--p");
    Fixture::anonymous(&mut space, STUB + 4 * h, h, RW);
    Fixture::protocol_page(stub + 4 * h, &vec![0; h as usize], "rw-p");
    unsafe { space.unmap(STUB + 5 * h, h) }.unwrap();
    assert_eq!(Fixture::permissions(stub + 5 * h).as_deref(), Some("---p"));
    Fixture::protocol_page(guest, &guest_bytes, "rw-p");
    // 原Go清扫保持stub，边界恰好等于pin外侧不能误报重叠。
    unsafe { space.unmap(0, STUB) }.unwrap();
    unsafe { space.unmap(STUB + cap, h) }.unwrap();
    assert!(space.mapping(0).unwrap().is_none());
    assert_eq!(Fixture::permissions(guest).as_deref(), Some("---p"));
    for (index, page) in pages.iter().enumerate().take(4).skip(1) {
        Fixture::protocol_page(
            stub + index as u64 * h,
            page,
            if index == 2 { "r--p" } else { "rw-p" },
        );
    }
}
