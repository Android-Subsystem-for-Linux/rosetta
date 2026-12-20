use super::*;

#[test]
fn anonymous_replacement_is_real_memory_and_reset_reclaims_zero_pages() {
    let mut reservation = Fixture::reservation(3);
    let page = reservation.page_size();
    let base = reservation.base();
    Fixture::anonymous(&mut reservation, page, page);
    assert_eq!(Fixture::permissions(base).as_deref(), Some("---p"));
    assert_eq!(
        Fixture::permissions(base + page as u64).as_deref(),
        Some("rw-p")
    );
    for offset in 0..page {
        assert_eq!(Fixture::read(base, page + offset), 0);
        Fixture::write(base, page + offset, (offset % 251 + 1) as u8);
    }
    reservation.protect(page, page, libc::PROT_READ).unwrap();
    assert_eq!(
        Fixture::permissions(base + page as u64).as_deref(),
        Some("r--p")
    );
    for offset in 0..page {
        assert_eq!(Fixture::read(base, page + offset), (offset % 251 + 1) as u8);
    }
    Fixture::must_succeed(unsafe { reservation.reset(page, page) });
    assert_eq!(
        Fixture::permissions(base + page as u64).as_deref(),
        Some("---p")
    );
    Fixture::guarded(&reservation);
    Fixture::anonymous(&mut reservation, page, page);
    for offset in 0..page {
        assert_eq!(Fixture::read(base, page + offset), 0);
    }
    Fixture::guarded(&reservation);
}

#[test]
fn reservation_moves_threads_and_drop_releases_only_its_whole_allocation() {
    if std::env::var_os("SHIM_RESERVATION_DROP_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::memory::reservation::tests::anonymous::reservation_moves_threads_and_drop_releases_only_its_whole_allocation",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("SHIM_RESERVATION_DROP_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            output.status.code() == Some(73),
            "{:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let mut reservation = Fixture::reservation(3);
    let base = reservation.base();
    let page = reservation.page_size();
    let guard = base - page as u64;
    let mut other = Fixture::reservation(1);
    Fixture::anonymous(&mut other, 0, page);
    Fixture::write(other.base(), 0, 0x72);
    Fixture::anonymous(&mut reservation, 0, page);
    Fixture::write(base, 0, 0x91);
    let reservation = std::thread::spawn(move || {
        assert_eq!(Fixture::read(reservation.base(), 0), 0x91);
        Fixture::must_succeed(unsafe { reservation.reset(0, page) });
        Fixture::anonymous(&mut reservation, page * 2, page);
        Fixture::write(reservation.base(), page * 3 - 1, 0x37);
        reservation
    })
    .join()
    .unwrap();
    assert_eq!(Fixture::read(base, page * 3 - 1), 0x37);
    Fixture::guarded(&reservation);
    drop(reservation);
    // 隔离进程内不再分配或读取 maps；只做 mincore，再直接退出，避免
    // 已释放地址被其他测试或这次观测自己的堆分配复用而制造假失败。
    let other_intact = Fixture::read(other.base(), 0) == 0x72;
    let mut released = true;
    let mut resident = 0u8;
    for index in 0..5 {
        let address = (guard as usize + page * index) as *mut libc::c_void;
        let result = unsafe { libc::mincore(address, page, &mut resident) };
        released &= result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOMEM);
    }
    unsafe {
        // 专用成功码也保证 --exact 名称失配而跑 0 tests 时不能假通过。
        libc::_exit(if released && other_intact { 73 } else { 95 });
    }
}
