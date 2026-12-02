use super::*;

#[test]
fn invalid_later_pin_ranges_never_mark_or_modify_the_valid_prefix() {
    let invalid = [
        STUB + PAGE..STUB + 2 * PAGE, // 真正的映射洞。
        STUB..STUB + 3 * PAGE,        // 首段已映射，不能漏掉中间洞。
    ];
    for invalid in invalid {
        let mut space = Fixture::protocol_space(Arc::new(Table::default()));
        Fixture::anonymous(&mut space, STUB, PAGE, RW);
        Fixture::anonymous(&mut space, STUB + 2 * PAGE, PAGE, RW);
        let base = space.host_address(STUB, 3 * PAGE).unwrap();
        let first = Fixture::protocol_fill_page(base, 0x23);
        let rows = Fixture::protocol_rows(&space);
        assert_eq!(
            space
                .pin_protocol(&[STUB..STUB + PAGE, invalid.clone()])
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EINVAL),
            "invalid later range={invalid:?}"
        );
        assert_eq!(Fixture::protocol_rows(&space), rows);
        // 这些操作真实成功，证明前缀不只是元数据看似没变，而是未被pin。
        unsafe { space.protect(STUB, PAGE, libc::PROT_READ) }.unwrap();
        Fixture::protocol_page(base, &first, "r--p");
        unsafe { space.unmap(STUB, PAGE) }.unwrap();
        assert!(space.mapping(STUB).unwrap().is_none());
    }
}
