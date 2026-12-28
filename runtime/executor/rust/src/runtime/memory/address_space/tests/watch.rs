//! 折叠数据的页去写；写故障达到预算后不再折叠，映射移除后重新计数。
use super::*;

#[test]
fn data_pages_fold_until_their_write_faults_reach_the_budget() {
    let mut space = Fixture::empty();
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    Fixture::anonymous(&mut space, 2 * PAGE, PAGE, libc::PROT_READ);
    Fixture::anonymous(&mut space, 3 * PAGE, PAGE, libc::PROT_NONE);
    // 只读页（如 Full-RELRO GOT）允许折叠进 folded_readonly（不进入 watched、不去写，
    // 映射编辑时仍须暂停）；PROT_NONE 或越界范围不折叠。
    assert!(!space.watch_data(3 * PAGE..3 * PAGE + 8).unwrap());
    assert!(!space.watch_data(CAPACITY - 8..CAPACITY + 8).unwrap());
    assert!(space.watch_data(2 * PAGE..2 * PAGE + 8).unwrap());
    assert!(space.has_folded_readonly(2 * PAGE..2 * PAGE + 8));
    assert!(space.edit_affects_code(2 * PAGE, PAGE));
    assert!(!space.watches(2 * PAGE..3 * PAGE));
    assert!(!space.unwatch_code(2 * PAGE).unwrap());
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("rw-p")
    );
    assert!(!space.edit_affects_code(PAGE, PAGE));
    for _ in 0..64 {
        assert!(space.watch_data(PAGE + 8..PAGE + 16).unwrap());
        assert_eq!(
            Fixture::guest_permissions(&space, PAGE).as_deref(),
            Some("r--p")
        );
        // 映射编辑须暂停并撤下读取它的产物。
        assert!(space.edit_affects_code(PAGE + 0x800, 8));
        assert!(space.unwatch_code(PAGE + 0x10).unwrap());
        assert_eq!(
            Fixture::guest_permissions(&space, PAGE).as_deref(),
            Some("rw-p")
        );
    }
    assert!(!space.watch_data(PAGE + 8..PAGE + 16).unwrap());
    assert!(!space.watches(PAGE..2 * PAGE));
    unsafe { space.unmap(PAGE, PAGE) }.unwrap();
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    assert!(space.watch_data(PAGE + 8..PAGE + 16).unwrap());
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("r--p")
    );
}
