//! 验证协议字节范围覆盖的实际 ABI 页，不依赖已有映射或发射器。

#[test]
fn protocol_byte_ranges_round_outward_without_hiding_empty_or_overflowing_ranges() {
    for (bytes, expected) in [
        (0x1000..0x1001, 0x1000..0x2000),
        (0x1001..0x2000, 0x1000..0x2000),
        (0x1fff..0x2001, 0x1000..0x3000),
        (0..0x1000, 0..0x1000),
        (
            (u64::MAX - 4096)..(u64::MAX - 4095),
            (u64::MAX - 8191)..(u64::MAX - 4095),
        ),
    ] {
        assert_eq!(crate::runtime::shared::pages(bytes).unwrap(), expected);
    }
    for (bytes, errno) in [
        (0..0, libc::EINVAL),
        (std::ops::Range { start: 2, end: 1 }, libc::EINVAL),
        (0..u64::MAX, libc::EOVERFLOW),
    ] {
        assert_eq!(
            crate::runtime::shared::pages(bytes)
                .unwrap_err()
                .raw_os_error(),
            Some(errno)
        );
    }
}
