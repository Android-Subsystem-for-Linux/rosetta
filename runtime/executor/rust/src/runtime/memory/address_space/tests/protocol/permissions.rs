use super::*;

#[test]
fn pinned_tail_preempts_holes_and_readonly_files_without_modifying_the_prefix() {
    let h = Fixture::host_page();
    for hole in [true, false] {
        let table = if hole {
            Arc::new(Table::default())
        } else {
            Fixture::table(Fixture::protocol_file(3, rustix::fs::OFlags::RDONLY))
        };
        let mut space = Fixture::protocol_space(table);
        let stub = space.host_address(STUB, 3 * h).unwrap();
        Fixture::anonymous(&mut space, STUB, h, RW);
        Fixture::anonymous(&mut space, STUB + 2 * h, h, RW);
        let first = Fixture::protocol_fill_page(stub, 0x4a);
        let last = Fixture::protocol_fill_page(stub + 2 * h, 0xd2);
        unsafe { space.protect(STUB + 2 * h, h, libc::PROT_READ) }.unwrap();
        if !hole {
            unsafe { space.map(Fixture::arguments(STUB + h, h, libc::PROT_READ, SHARED, h)) }
                .unwrap();
        }
        let pinned = STUB + 2 * h..STUB + 3 * h;
        space.pin_protocol(std::slice::from_ref(&pinned)).unwrap();
        let rows = Fixture::protocol_rows(&space);
        Fixture::errno(
            unsafe { space.protect(STUB, 3 * h, libc::PROT_READ) },
            libc::EBUSY,
        );
        assert_eq!(Fixture::protocol_rows(&space), rows);
        Fixture::protocol_page(stub, &first, "rw-p");
        Fixture::protocol_page(stub + 2 * h, &last, "r--p");
        if hole {
            assert!(space.mapping(STUB + h).unwrap().is_none());
            assert_eq!(Fixture::permissions(stub + h).as_deref(), Some("---p"));
        } else {
            Fixture::protocol_page(stub + h, &vec![2; h as usize], "r--s");
            assert_eq!(space.mapping(STUB + h).unwrap().unwrap().offset, h);
        }
        unsafe { space.protect(STUB, h, libc::PROT_READ) }.unwrap();
        Fixture::protocol_page(stub, &first, "r--p");
    }
}
