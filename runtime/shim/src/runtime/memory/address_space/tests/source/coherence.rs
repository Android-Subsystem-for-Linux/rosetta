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
    let base = space.window_base().unwrap();
    Fixture::store(base + 4 * PAGE + 64, 0xc7); // COW: same inode, different contents
    Fixture::store(base + 64, 0xb3);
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
    unsafe { space.protect(2 * PAGE, PAGE, RW) }.unwrap();
    assert_eq!(space.read_source_bytes(2 * PAGE + 64, 1).unwrap(), [0xb3]);
    assert_eq!(
        space
            .read_code(2 * PAGE + 64, 1)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EACCES)
    );
}
