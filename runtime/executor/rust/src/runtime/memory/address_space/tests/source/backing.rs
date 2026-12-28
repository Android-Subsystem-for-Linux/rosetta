use super::*;

#[test]
fn snapshot_uses_private_cow_bytes_instead_of_the_backing_file() {
    let file = Fixture::opened(1, &[rustix::fs::OFlags::RDONLY])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let mut space = Fixture::space(Arc::clone(&table));
    unsafe {
        space.map(Fixture::arguments(
            0,
            PAGE,
            RW | libc::PROT_EXEC,
            PRIVATE,
            0,
        ))
    }
    .unwrap();
    Fixture::store(space.guest_host_va(23), 0xa7);
    unsafe { space.protect(0, PAGE, RX) }.unwrap();
    let mut expected = vec![1; PAGE as usize];
    expected[23] = 0xa7;
    assert_eq!(space.read_code(0, PAGE as usize).unwrap(), expected);
    let mut backing = vec![0; PAGE as usize];
    assert_eq!(
        rustix::io::pread(table.get(10).unwrap().file(), &mut backing, 0).unwrap(),
        backing.len()
    );
    assert_eq!(backing, vec![1; PAGE as usize]);
}

#[test]
fn last_file_page_keeps_zero_and_dirty_bytes_beyond_the_real_eof() {
    let file = Fixture::opened(2, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    rustix::fs::ftruncate(&file, PAGE + 17).unwrap();
    let table = Fixture::table(file);
    let mut space = Fixture::space(Arc::clone(&table));
    unsafe {
        space.map(Fixture::arguments(
            0,
            2 * PAGE,
            RW | libc::PROT_EXEC,
            SHARED,
            0,
        ))
    }
    .unwrap();
    assert_eq!(
        space.read_code(PAGE + 9, 40).unwrap(),
        [vec![2; 8], vec![0; 32]].concat()
    );
    let address = space.guest_host_va(PAGE + 61);
    Fixture::store(address, 0xd7);
    unsafe { space.protect(0, 2 * PAGE, RX) }.unwrap();
    let mut expected = vec![0; 2 * PAGE as usize];
    expected[..PAGE as usize].fill(1);
    expected[PAGE as usize..PAGE as usize + 17].fill(2);
    expected[PAGE as usize + 61] = 0xd7;
    assert_eq!(space.read_code(0, expected.len()).unwrap(), expected);
    let resource = table.get(10).unwrap();
    assert_eq!(
        rustix::fs::fstat(resource.file()).unwrap().st_size,
        (PAGE + 17) as i64
    );
    let mut backing = [0xff];
    assert_eq!(
        rustix::io::pread(resource.file(), &mut backing, PAGE + 61).unwrap(),
        0
    );
    assert_eq!(Fixture::byte(space.guest_host_va(PAGE + 61)), 0xd7);
}
