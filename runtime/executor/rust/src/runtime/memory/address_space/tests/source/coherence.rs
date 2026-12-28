use super::*;

#[test]
fn maintenance_finds_backing_offsets_and_reads_rw_without_admitting_execution() {
    let file = Fixture::opened(2, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = Fixture::space(Fixture::table(file));
    for (address, length, protection, flags, offset) in [
        (0, 2 * PAGE, RW, SHARED, 0),
        (2 * PAGE, 2 * PAGE, RX, SHARED, 0),
        (4 * PAGE, PAGE, RW | libc::PROT_EXEC, PRIVATE, 0),
        (5 * PAGE, PAGE, RX, SHARED, PAGE),
    ] {
        unsafe {
            space.map(Fixture::arguments(
                address, length, protection, flags, offset,
            ))
        }
        .unwrap();
    }
    Fixture::store(space.guest_host_va(4 * PAGE + 64), 0xc7); // COW: same inode, different contents
    Fixture::store(space.guest_host_va(64), 0xb3);
    assert_eq!(space.read_source_bytes(64, 1).unwrap(), [0xb3]);
    assert_eq!(
        space.read_code(64, 1).unwrap_err().raw_os_error(),
        Some(libc::EACCES)
    );
    assert_eq!(space.read_code(2 * PAGE + 64, 1).unwrap(), [0xb3]);
    assert_eq!(space.read_code(4 * PAGE + 64, 1).unwrap(), [0xc7]);
    assert_eq!(
        space.code_aliases(64..128).unwrap(),
        [
            64..128,
            2 * PAGE + 64..2 * PAGE + 128,
            4 * PAGE + 64..4 * PAGE + 128,
        ]
    );
    assert_eq!(
        space.code_aliases(PAGE + 64..PAGE + 128).unwrap(),
        [
            PAGE + 64..PAGE + 128,
            3 * PAGE + 64..3 * PAGE + 128,
            5 * PAGE + 64..5 * PAGE + 128,
        ]
    );
    unsafe { space.protect(2 * PAGE, PAGE, libc::PROT_READ) }.unwrap();
    assert_eq!(space.read_source_bytes(2 * PAGE + 64, 1).unwrap(), [0xb3]);
    assert_eq!(
        space
            .read_code(2 * PAGE + 64, 1)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EACCES)
    );
}

#[test]
fn code_aliases_spans_gaps_multiple_mappings_and_deduplicates() {
    let file_a = Fixture::opened(2, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let file_b = Fixture::opened(1, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let table = Arc::new(Table::seeded(7, 1, Arc::new(file_a)).unwrap());
    table
        .updated(Update {
            base_revision: 0,
            revision: 1,
            descriptors: vec![(2, 0, 0)],
            upsert: vec![(8, 2)],
            removed: Vec::new(),
            retired: Vec::new(),
            files: vec![file_b],
        })
        .unwrap();
    let mut space = AddressSpace::new(
        12 * PAGE as usize,
        STUB..STUB + 2 * Fixture::host_page(),
        table,
    )
    .unwrap();
    // [0..PAGE) 保持未映射；[PAGE..2*PAGE) 与 [2*PAGE..3*PAGE) 均映射 file_a 偏移 0（RW）；
    // [3*PAGE..4*PAGE) 映射 file_b 偏移 0（RW）；[6*PAGE..7*PAGE) 为 file_a RX 别名；
    // [8*PAGE..9*PAGE) 为 file_b RX 别名。
    for (address, fd, protection) in [
        (PAGE, 7u64, RW),
        (2 * PAGE, 7u64, RW),
        (3 * PAGE, 8u64, RW),
        (6 * PAGE, 7u64, RX),
        (8 * PAGE, 8u64, RX),
    ] {
        // SAFETY: 测试独占地址空间且尚未有执行线程。
        unsafe { space.map([address, PAGE, protection as u64, SHARED as u64, fd, 0]) }.unwrap();
    }
    assert_eq!(
        space.code_aliases(64..(3 * PAGE + 128)).unwrap(),
        [
            64..(3 * PAGE + 128),
            (6 * PAGE)..(7 * PAGE),
            (8 * PAGE)..(8 * PAGE + 128),
        ]
    );
}
