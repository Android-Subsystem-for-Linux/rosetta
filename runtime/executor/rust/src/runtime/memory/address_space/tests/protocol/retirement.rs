use super::*;

#[test]
fn retired_backing_and_pinned_subranges_remain_owned_until_address_space_drop() {
    let h = Fixture::host_page();
    let file = Fixture::protocol_file(4, rustix::fs::OFlags::RDWR);
    let table = Fixture::table(file);
    let resource = table.get(10).unwrap();
    let weak = Arc::downgrade(&resource);
    let fd = resource.file().as_raw_fd();
    let identity = resource.identity();
    drop(resource);
    let mut space = Fixture::protocol_space(Arc::clone(&table));
    let stub = space.host_address(STUB, 4 * h).unwrap();
    unsafe { space.map(Fixture::arguments(STUB, 4 * h, RW, SHARED, 0)) }.unwrap();
    let pinned = STUB + h..STUB + 3 * h;
    space.pin_protocol(std::slice::from_ref(&pinned)).unwrap();
    Fixture::retired(&table);
    assert_eq!(table.resource_count(), 0);
    assert_eq!(
        table.get(10).err().unwrap().raw_os_error(),
        Some(libc::EBADF)
    );
    assert!(weak.upgrade().is_some());
    assert!(unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0);
    let rows = Fixture::protocol_rows(&space);
    for index in 0..4 {
        let mapping = space.mapping(STUB + index * h).unwrap().unwrap();
        assert_eq!(mapping.resource.unwrap().identity(), identity);
        assert!(Arc::ptr_eq(
            mapping.resource.unwrap(),
            &weak.upgrade().unwrap()
        ));
        assert_eq!(
            mapping.offset + STUB + index * h - mapping.range.start,
            index * h
        );
        Fixture::protocol_page(stub + index * h, &vec![index as u8 + 1; h as usize], "rw-s");
    }
    // 此时同一FD id已从Table消失，pin拒绝仍应先于重新查FD或native mmap。
    Fixture::errno(
        unsafe { space.map(Fixture::arguments(STUB + h, h, RW, SHARED, h)) },
        libc::EBUSY,
    );
    Fixture::errno(
        unsafe { space.protect(STUB + h, h, libc::PROT_READ) },
        libc::EBUSY,
    );
    Fixture::errno(unsafe { space.unmap(STUB + h, h) }, libc::EBUSY);
    assert_eq!(Fixture::protocol_rows(&space), rows);
    unsafe { space.unmap(STUB, h) }.unwrap();
    unsafe { space.unmap(STUB + 3 * h, h) }.unwrap();
    assert_eq!(Fixture::permissions(stub).as_deref(), Some("---p"));
    assert_eq!(Fixture::permissions(stub + 3 * h).as_deref(), Some("---p"));
    let mapping = space.mapping(STUB + h).unwrap().unwrap();
    assert_eq!(mapping.range, STUB + h..STUB + 3 * h);
    assert_eq!(mapping.offset, h);
    assert!(weak.upgrade().is_some());
    assert!(unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0);
    let mut expected = vec![2; h as usize];
    expected[23] = 0xa7;
    Fixture::store(stub + h + 23, 0xa7); // pin禁止VMA编辑，保留正常RW payload写入。
    Fixture::protocol_page(stub + h, &expected, "rw-s");
    Fixture::protocol_page(stub + 2 * h, &vec![3; h as usize], "rw-s");
    {
        let retained = weak.upgrade().unwrap();
        let mut actual = vec![0; h as usize];
        assert_eq!(
            rustix::io::pread(retained.file(), &mut actual, h).unwrap(),
            h as usize
        );
        assert!(
            actual == expected,
            "shared payload must reach the retained backing"
        );
    }
    drop(space);
    assert!(weak.upgrade().is_none());
    // 不再对旧裸FD数字做操作，也不读取已释放地址；不声称pin防止外部shrink。
}
