use super::*;

#[test]
fn descriptor_rights_errors_keep_errno_old_bytes_and_a_usable_address_space() {
    let file = Fixture::opened(1, &[rustix::fs::OFlags::RDONLY])
        .pop()
        .unwrap();
    let mut space = Fixture::space(Fixture::table(file));
    Fixture::anonymous(&mut space, 0, PAGE, RW);
    Fixture::store(space.guest_host_va(0), 0xac);
    Fixture::errno(
        unsafe { space.map(Fixture::arguments(0, PAGE, RW, SHARED, 0)) },
        libc::EACCES,
    );
    assert_eq!(Fixture::entries(&space), vec![(0..PAGE, 0, RW)]);
    assert_eq!(Fixture::byte(space.guest_host_va(0)), 0xac);
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    Fixture::store(space.guest_host_va(PAGE), 0x79);
    assert_eq!(Fixture::byte(space.guest_host_va(PAGE)), 0x79);
}

#[test]
fn a_readonly_descriptor_still_supports_private_copy_on_write() {
    let file = Fixture::opened(1, &[rustix::fs::OFlags::RDONLY])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let mut space = Fixture::space(Arc::clone(&table));
    unsafe { space.map(Fixture::arguments(0, PAGE, RW, PRIVATE, 0)) }.unwrap();
    Fixture::store(space.guest_host_va(23), 0x47);
    assert_eq!(Fixture::byte(space.guest_host_va(23)), 0x47);
    let mut actual = vec![0; PAGE as usize];
    assert_eq!(
        rustix::io::pread(table.get(10).unwrap().file(), &mut actual, 0).unwrap(),
        PAGE as usize
    );
    assert_eq!(actual, vec![1; PAGE as usize]);
}

#[test]
fn protect_narrows_by_intersection_never_upgrades_and_rejects_prot_none() {
    let mut space = Fixture::empty();
    let rwx = RW | libc::PROT_EXEC;
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    Fixture::anonymous(&mut space, 0, PAGE, rwx);
    Fixture::anonymous(&mut space, PAGE, PAGE, rx);
    Fixture::anonymous(&mut space, 2 * PAGE, PAGE, RW);
    Fixture::anonymous(&mut space, 3 * PAGE, PAGE, libc::PROT_READ);
    Fixture::anonymous(&mut space, 4 * PAGE, PAGE, libc::PROT_EXEC);
    Fixture::store(space.guest_host_va(0), 0x68);
    Fixture::store(space.guest_host_va(2 * PAGE), 0x91);
    // PROT_NONE 必须走 munmap，不改动任何现有映射。
    Fixture::errno(
        unsafe { space.protect(0, 5 * PAGE, libc::PROT_NONE) },
        libc::EINVAL,
    );
    assert_eq!(
        Fixture::entries(&space),
        vec![
            (0..PAGE, 0, rwx),
            (PAGE..2 * PAGE, 0, rx),
            (2 * PAGE..3 * PAGE, 0, RW),
            (3 * PAGE..4 * PAGE, 0, libc::PROT_READ),
            (4 * PAGE..5 * PAGE, 0, libc::PROT_EXEC),
        ]
    );
    // 模拟 gVisor 懒提权（如 RW -> RWX）后降权（RWX -> RX）：逐段按 `entry.protection & RX` 收窄，
    // RW 降为 R（去写且绝不授予 EXEC）、R 保持 R、RWX 降为 RX、X 保持 X。
    unsafe { space.protect(0, 5 * PAGE, rx) }.unwrap();
    assert_eq!(
        Fixture::entries(&space),
        vec![
            (0..PAGE, 0, rx),
            (PAGE..2 * PAGE, 0, rx),
            (2 * PAGE..3 * PAGE, 0, libc::PROT_READ),
            (3 * PAGE..4 * PAGE, 0, libc::PROT_READ),
            (4 * PAGE..5 * PAGE, 0, libc::PROT_EXEC),
        ]
    );
    assert_eq!(
        Fixture::guest_permissions(&space, 0).as_deref(),
        Some("r--p")
    );
    assert_eq!(
        Fixture::guest_permissions(&space, 2 * PAGE).as_deref(),
        Some("r--p")
    );
    assert_eq!(Fixture::byte(space.guest_host_va(0)), 0x68);
    assert_eq!(Fixture::byte(space.guest_host_va(2 * PAGE)), 0x91);

    // 再按 RW 收窄：RX -> R（去 EXEC 且不加写）、R 保持 R、纯 X 与 RW 无交集则解除映射回归 PROT_NONE。
    unsafe { space.protect(0, 5 * PAGE, RW) }.unwrap();
    assert_eq!(
        Fixture::entries(&space),
        vec![
            (0..PAGE, 0, libc::PROT_READ),
            (PAGE..2 * PAGE, 0, libc::PROT_READ),
            (2 * PAGE..3 * PAGE, 0, libc::PROT_READ),
            (3 * PAGE..4 * PAGE, 0, libc::PROT_READ),
        ]
    );
    assert!(space.mapping(4 * PAGE).unwrap().is_none());
    assert_eq!(
        Fixture::guest_permissions(&space, 0).as_deref(),
        Some("r--p")
    );
    assert_eq!(
        Fixture::guest_permissions(&space, 4 * PAGE).as_deref(),
        Some("---p")
    );
}

#[test]
fn protect_skips_logical_holes_and_preserves_exec_in_ledger_while_stripping_native_exec() {
    let mut space = Fixture::empty();
    let rwx = RW | libc::PROT_EXEC;
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    Fixture::anonymous(&mut space, 0, PAGE, rwx);
    Fixture::anonymous(&mut space, 2 * PAGE, PAGE, rwx);
    Fixture::store(space.guest_host_va(3), 0x52);
    Fixture::store(space.guest_host_va(2 * PAGE + 5), 0x7a);
    // 中间 [PAGE..2*PAGE) 为空洞：静默跳过空洞，两端均从 RWX 降权至 RX，宿主权限剥离 EXEC。
    unsafe { space.protect(0, 3 * PAGE, rx) }.unwrap();
    assert_eq!(
        Fixture::entries(&space),
        vec![(0..PAGE, 0, rx), (2 * PAGE..3 * PAGE, 0, rx)]
    );
    assert!(space.mapping(PAGE).unwrap().is_none());
    assert_eq!(
        Fixture::guest_permissions(&space, 0).as_deref(),
        Some("r--p")
    );
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("---p")
    );
    assert_eq!(
        Fixture::guest_permissions(&space, 2 * PAGE).as_deref(),
        Some("r--p")
    );
    assert_eq!(Fixture::byte(space.guest_host_va(3)), 0x52);
    assert_eq!(Fixture::byte(space.guest_host_va(2 * PAGE + 5)), 0x7a);
    // 再降权至 PROT_READ：跨空洞同样返回 Ok(())。
    unsafe { space.protect(0, 3 * PAGE, libc::PROT_READ) }.unwrap();
    assert_eq!(
        Fixture::entries(&space),
        vec![
            (0..PAGE, 0, libc::PROT_READ),
            (2 * PAGE..3 * PAGE, 0, libc::PROT_READ)
        ]
    );
    assert_eq!(
        Fixture::guest_permissions(&space, 0).as_deref(),
        Some("r--p")
    );
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("---p")
    );
    // 纯空洞区间同样静默返回 Ok(())。
    unsafe { space.protect(PAGE, PAGE, libc::PROT_READ) }.unwrap();
    assert!(space.mapping(PAGE).unwrap().is_none());
}
