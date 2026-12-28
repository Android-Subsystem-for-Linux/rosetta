use super::*;

#[test]
fn invalid_later_pin_ranges_never_mark_or_modify_the_valid_prefix() {
    let h = Fixture::host_page();
    let invalid = [
        STUB + h..STUB + 2 * h, // 真正的映射洞。
        STUB..STUB + 3 * h,     // 首段已映射，不能漏掉中间洞。
    ];
    for invalid in invalid {
        let mut space = Fixture::protocol_space(Arc::new(Table::default()));
        Fixture::anonymous(&mut space, STUB, h, RW);
        Fixture::anonymous(&mut space, STUB + 2 * h, h, RW);
        let base = space.host_address(STUB, 3 * h).unwrap();
        let first = Fixture::protocol_fill_page(base, 0x23);
        let rows = Fixture::protocol_rows(&space);
        assert_eq!(
            space
                .pin_protocol(&[STUB..STUB + h, invalid.clone()])
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EINVAL),
            "invalid later range={invalid:?}"
        );
        assert_eq!(Fixture::protocol_rows(&space), rows);
        // 这些操作真实成功，证明前缀不只是元数据看似没变，而是未被pin。
        unsafe { space.protect(STUB, h, libc::PROT_READ) }.unwrap();
        Fixture::protocol_page(base, &first, "r--p");
        unsafe { space.unmap(STUB, h) }.unwrap();
        assert!(space.mapping(STUB).unwrap().is_none());
    }
}
