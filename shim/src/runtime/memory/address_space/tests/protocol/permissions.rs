use super::*;

#[test]
fn pinned_tail_preempts_holes_and_readonly_files_without_modifying_the_prefix() {
    for hole in [true, false] {
        let table = if hole {
            Arc::new(Table::default())
        } else {
            Fixture::table(
                Fixture::opened(3, &[rustix::fs::OFlags::RDONLY])
                    .pop()
                    .unwrap(),
            )
        };
        let mut space = Fixture::protocol_space(table);
        let stub = space.host_address(STUB, 3 * PAGE).unwrap();
        Fixture::anonymous(&mut space, STUB, PAGE, RW);
        Fixture::anonymous(&mut space, STUB + 2 * PAGE, PAGE, RW);
        let first = Fixture::protocol_fill_page(stub, 0x4a);
        let last = Fixture::protocol_fill_page(stub + 2 * PAGE, 0xd2);
        unsafe { space.protect(STUB, PAGE, libc::PROT_READ) }.unwrap();
        unsafe { space.protect(STUB + 2 * PAGE, PAGE, libc::PROT_READ) }.unwrap();
        if !hole {
            unsafe {
                space.map(Fixture::arguments(
                    STUB + PAGE,
                    PAGE,
                    libc::PROT_READ,
                    SHARED,
                    PAGE,
                ))
            }
            .unwrap();
        }
        let pinned = STUB + 2 * PAGE..STUB + 3 * PAGE;
        space.pin_protocol(std::slice::from_ref(&pinned)).unwrap();
        let rows = Fixture::protocol_rows(&space);
        Fixture::errno(unsafe { space.protect(STUB, 3 * PAGE, RW) }, libc::EBUSY);
        assert_eq!(Fixture::protocol_rows(&space), rows);
        Fixture::protocol_page(stub, &first, "r--p");
        Fixture::protocol_page(stub + 2 * PAGE, &last, "r--p");
        if hole {
            assert!(space.mapping(STUB + PAGE).unwrap().is_none());
            assert_eq!(Fixture::permissions(stub + PAGE).as_deref(), Some("---p"));
        } else {
            Fixture::protocol_page(stub + PAGE, &[2; PAGE as usize], "r--s");
            assert_eq!(space.mapping(STUB + PAGE).unwrap().unwrap().offset, PAGE);
        }
        unsafe { space.protect(STUB, PAGE, RW) }.unwrap();
        Fixture::protocol_page(stub, &first, "rw-p");
    }
}
