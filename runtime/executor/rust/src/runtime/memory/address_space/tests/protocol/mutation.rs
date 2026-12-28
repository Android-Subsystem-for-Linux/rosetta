use super::*;

#[test]
fn overlapping_edits_preflight_both_real_projections_before_changing_any_page() {
    let mut space = Fixture::protocol_space(Arc::new(Table::default()));
    let h = Fixture::host_page();
    let cap = Fixture::protocol_capacity();
    let guest = space.window_base().unwrap();
    let stub = space.host_address(STUB, cap).unwrap();
    Fixture::anonymous(&mut space, 0, cap, RW);
    Fixture::anonymous(&mut space, STUB, cap, RW);
    let guest_pages: Vec<_> = (0..6)
        .map(|index| Fixture::protocol_fill_page(guest + index * h, 0x21 + index as u8))
        .collect();
    let stub_pages: Vec<_> = (0..6)
        .map(|index| Fixture::protocol_fill_page(stub + index * h, 0x91 + index as u8))
        .collect();
    let pinned = STUB + 2 * h..STUB + 4 * h;
    space.pin_protocol(std::slice::from_ref(&pinned)).unwrap();
    let rows = Fixture::protocol_rows(&space);
    for operation in 0..3 {
        for target in [
            STUB + 2 * h..STUB + 3 * h,
            STUB + h..STUB + 3 * h,
            STUB + 3 * h..STUB + 5 * h,
            STUB..STUB + cap,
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
                let offset = index as u64 * h;
                Fixture::protocol_page(guest + offset, guest_page, "rw-p");
                Fixture::protocol_page(stub + offset, stub_page, "rw-p");
            }
        }
    }
    Fixture::errno(unsafe { space.unmap(0, STUB + cap) }, libc::EBUSY);
    assert_eq!(Fixture::protocol_rows(&space), rows);
    for (index, (guest_page, stub_page)) in guest_pages.iter().zip(&stub_pages).enumerate() {
        let offset = index as u64 * h;
        Fixture::protocol_page(guest + offset, guest_page, "rw-p");
        Fixture::protocol_page(stub + offset, stub_page, "rw-p");
    }
    assert_eq!(space.window_base().unwrap(), guest);
}
