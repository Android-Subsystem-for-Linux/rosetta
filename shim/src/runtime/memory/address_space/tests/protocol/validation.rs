use super::*;

#[test]
fn invalid_later_pin_ranges_never_mark_or_modify_the_valid_prefix() {
    let top_page = u64::MAX - PAGE + 1;
    let invalid = [
        (STUB + PAGE..STUB + 2 * PAGE, libc::EINVAL), // 真正的映射洞。
        (STUB..STUB + 3 * PAGE, libc::EINVAL),        // 首段已映射，不能漏掉中间洞。
        (0..PAGE, libc::EINVAL),
        (CAPACITY..CAPACITY + PAGE, libc::ENOMEM),
        (STUB + CAPACITY..STUB + CAPACITY + PAGE, libc::ENOMEM),
        (STUB + 1..STUB + PAGE + 1, libc::EINVAL),
        (
            Range {
                start: STUB,
                end: STUB,
            },
            libc::EINVAL,
        ),
        (
            Range {
                start: STUB + PAGE,
                end: STUB,
            },
            libc::EINVAL,
        ),
        // Range无独立length；地址上界回绕表现为反向范围，必须先拒绝。
        (
            Range {
                start: top_page,
                end: 0,
            },
            libc::EINVAL,
        ),
        (STUB..top_page, libc::ENOMEM),
    ];
    for (invalid, errno) in invalid {
        let mut space = Fixture::protocol_space(Arc::new(Table::default()));
        Fixture::anonymous(&mut space, 0, PAGE, RW);
        Fixture::anonymous(&mut space, STUB, PAGE, RW);
        Fixture::anonymous(&mut space, STUB + 2 * PAGE, PAGE, RW);
        let guest = space.window_base().unwrap();
        let base = space.host_address(STUB, 3 * PAGE).unwrap();
        let guest_bytes = Fixture::protocol_fill_page(guest, 0x52);
        let first = Fixture::protocol_fill_page(base, 0x23);
        let last = Fixture::protocol_fill_page(base + 2 * PAGE, 0xa6);
        let rows = Fixture::protocol_rows(&space);
        assert_eq!(
            space.pin_protocol(&[]).unwrap_err().raw_os_error(),
            Some(libc::EINVAL)
        );
        assert_eq!(
            space
                .pin_protocol(&[STUB..STUB + PAGE, invalid.clone()])
                .unwrap_err()
                .raw_os_error(),
            Some(errno),
            "invalid later range={invalid:?}"
        );
        assert_eq!(Fixture::protocol_rows(&space), rows);
        Fixture::protocol_page(guest, &guest_bytes, "rw-p");
        Fixture::protocol_page(base, &first, "rw-p");
        Fixture::protocol_page(base + 2 * PAGE, &last, "rw-p");
        assert_eq!(Fixture::permissions(base + PAGE).as_deref(), Some("---p"));
        // 这些操作真实成功，证明前缀不只是元数据看似没变，而是未被pin。
        unsafe { space.protect(STUB, PAGE, libc::PROT_READ) }.unwrap();
        Fixture::protocol_page(base, &first, "r--p");
        Fixture::anonymous(&mut space, STUB, PAGE, RW);
        Fixture::protocol_page(base, &[0; PAGE as usize], "rw-p");
        unsafe { space.unmap(STUB, PAGE) }.unwrap();
        assert!(space.mapping(STUB).unwrap().is_none());
        Fixture::protocol_page(base + 2 * PAGE, &last, "rw-p");
    }
}
