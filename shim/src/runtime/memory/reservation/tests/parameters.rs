use super::*;

#[test]
fn explicit_capacity_must_be_whole_host_pages_without_guard_overflow() {
    let page = Fixture::page_size();
    for capacity in [0, 1, page - 1, page + 1] {
        Fixture::errno(Reservation::new(capacity), libc::EINVAL);
    }
    Fixture::errno(Reservation::new(usize::MAX / page * page), libc::EOVERFLOW);
    let reservation = Fixture::reservation(3);
    assert_eq!(reservation.page_size(), page);
    assert_eq!(reservation.capacity(), page * 3);
    assert!(reservation.base().is_multiple_of(page as u64));
    Fixture::guarded(&reservation);
}

#[test]
fn mutations_validate_whole_ranges_and_never_accept_either_guard() {
    let mut reservation = Fixture::reservation(2);
    let page = reservation.page_size();
    let size = reservation.capacity();
    for (offset, length, expected) in [
        (0, 0, libc::EINVAL),
        (1, page, libc::EINVAL),
        (0, page - 1, libc::EINVAL),
        (size, page, libc::EINVAL),
        (page, size, libc::EINVAL),
        (usize::MAX / page * page, page, libc::EOVERFLOW),
    ] {
        Fixture::errno(unsafe { reservation.reset(offset, length) }, expected);
        Fixture::errno(
            reservation.protect(offset, length, libc::PROT_READ),
            expected,
        );
    }
    Fixture::guarded(&reservation);
    assert_eq!(
        Fixture::permissions(reservation.base()).as_deref(),
        Some("---p")
    );
}

#[test]
fn replacement_requires_fixed_and_rejects_growth_or_hugepage_flags() {
    let mut reservation = Fixture::reservation(1);
    let page = reservation.page_size();
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    for flags in [
        flags,
        flags | linux_raw_sys::general::MAP_FIXED_NOREPLACE as i32,
        flags | libc::MAP_FIXED | linux_raw_sys::general::MAP_FIXED_NOREPLACE as i32,
        flags | libc::MAP_FIXED | libc::MAP_GROWSDOWN,
        flags | libc::MAP_FIXED | libc::MAP_HUGETLB,
    ] {
        Fixture::errno(
            unsafe { reservation.replace(0, page, libc::PROT_READ, flags, None, 0) },
            libc::EINVAL,
        );
    }
    Fixture::guarded(&reservation);
}

#[test]
fn replacement_checks_file_alignment_and_off_t_without_limiting_native_extent() {
    let mut reservation = Fixture::reservation(1);
    let page = reservation.page_size();
    let flags = libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    for (offset, expected) in [
        (1, libc::EINVAL),
        (u64::MAX / page as u64 * page as u64, libc::EOVERFLOW),
    ] {
        Fixture::errno(
            unsafe { reservation.replace(0, page, libc::PROT_READ, flags, None, offset) },
            expected,
        );
    }
    assert_eq!(
        Fixture::permissions(reservation.base()).as_deref(),
        Some("---p")
    );
    // 匿名 MAP_PRIVATE 的 pgoff 由内核覆盖；可表示的 offset 不能因
    // offset+length 超出 off_t 而被额外拒绝。
    Fixture::must_succeed(unsafe {
        reservation.replace(
            0,
            page,
            libc::PROT_READ,
            flags,
            None,
            libc::off_t::MAX as u64 / page as u64 * page as u64,
        )
    });
    assert_eq!(Fixture::read(reservation.base(), 0), 0);
    Fixture::guarded(&reservation);
}
