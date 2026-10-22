use super::*;

#[test]
fn overlapping_edits_preflight_both_real_projections_before_changing_any_page() {
    let mut space = Fixture::protocol_space(Arc::new(Table::default()));
    let guest = space.window_base().unwrap();
    let stub = space.host_address(STUB, CAPACITY).unwrap();
    Fixture::anonymous(&mut space, 0, CAPACITY, RW);
    Fixture::anonymous(&mut space, STUB, CAPACITY, RW);
    let guest_pages: Vec<_> = (0..6)
        .map(|index| Fixture::protocol_fill_page(guest + index * PAGE, 0x21 + index as u8))
        .collect();
    let stub_pages: Vec<_> = (0..6)
        .map(|index| Fixture::protocol_fill_page(stub + index * PAGE, 0x91 + index as u8))
        .collect();
    let pinned = STUB + 2 * PAGE..STUB + 4 * PAGE;
    space.pin_protocol(std::slice::from_ref(&pinned)).unwrap();
    let rows = Fixture::protocol_rows(&space);
    for operation in 0..3 {
        for target in [
            STUB + 2 * PAGE..STUB + 3 * PAGE,
            STUB + PAGE..STUB + 3 * PAGE,
            STUB + 3 * PAGE..STUB + 5 * PAGE,
            STUB..STUB + CAPACITY,
        ] {
            let length = target.end - target.start;
            let result = unsafe {
                match operation {
                    0 => space
                        .map(Fixture::arguments(
                            target.start,
                            length,
                            RW,
                            PRIVATE | libc::MAP_ANONYMOUS,
                            0,
                        ))
                        .map(|_| ()),
                    1 => space.protect(target.start, length, libc::PROT_READ),
                    _ => space.unmap(target.start, length),
                }
            };
            Fixture::errno(result, libc::EBUSY);
            assert_eq!(Fixture::protocol_rows(&space), rows);
            for (index, (guest_page, stub_page)) in guest_pages.iter().zip(&stub_pages).enumerate()
            {
                let offset = index as u64 * PAGE;
                Fixture::protocol_page(guest + offset, guest_page, "rw-p");
                Fixture::protocol_page(stub + offset, stub_page, "rw-p");
            }
        }
    }
    Fixture::errno(unsafe { space.unmap(0, STUB + CAPACITY) }, libc::EBUSY);
    assert_eq!(Fixture::protocol_rows(&space), rows);
    for (index, (guest_page, stub_page)) in guest_pages.iter().zip(&stub_pages).enumerate() {
        let offset = index as u64 * PAGE;
        Fixture::protocol_page(guest + offset, guest_page, "rw-p");
        Fixture::protocol_page(stub + offset, stub_page, "rw-p");
    }
    // length型修改API仍必须先处理真正的u64加法溢出，且不碰已知映射。
    let start = u64::MAX - PAGE + 1;
    Fixture::errno(
        unsafe {
            space.map(Fixture::arguments(
                start,
                2 * PAGE,
                RW,
                PRIVATE | libc::MAP_ANONYMOUS,
                0,
            ))
        },
        libc::EOVERFLOW,
    );
    Fixture::errno(
        unsafe { space.protect(start, 2 * PAGE, RW) },
        libc::EOVERFLOW,
    );
    Fixture::errno(unsafe { space.unmap(start, 2 * PAGE) }, libc::EOVERFLOW);
    assert_eq!(Fixture::protocol_rows(&space), rows);
    for (index, (guest_page, stub_page)) in guest_pages.iter().zip(&stub_pages).enumerate() {
        let offset = index as u64 * PAGE;
        Fixture::protocol_page(guest + offset, guest_page, "rw-p");
        Fixture::protocol_page(stub + offset, stub_page, "rw-p");
    }
    assert_eq!(space.window_base().unwrap(), guest);
}
