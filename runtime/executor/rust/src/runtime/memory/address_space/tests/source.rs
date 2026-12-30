use super::*;

mod backing;
mod coherence;
mod faults;
mod x64;

const RX: i32 = libc::PROT_READ | libc::PROT_EXEC;

#[test]
fn reads_contiguous_executable_mappings_and_stops_at_budget_gap_or_permissions() {
    let mut space = Fixture::empty();
    let last_page = CAPACITY / PAGE - 1;
    for (page, byte) in [(0, 0x31), (1, 0x72), (3, 0x93), (last_page, 0xb5)] {
        Fixture::anonymous(&mut space, page * PAGE, PAGE, RW | libc::PROT_EXEC);
        unsafe {
            std::ptr::write_bytes(
                space.guest_host_va(page * PAGE) as *mut u8,
                byte,
                PAGE as usize,
            )
        };
        unsafe { space.protect(page * PAGE, PAGE, RX) }.unwrap();
    }
    Fixture::anonymous(&mut space, 2 * PAGE, PAGE, libc::PROT_READ);
    assert_eq!(
        space.read_code(PAGE - 8, 32).unwrap(),
        [vec![0x31; 8], vec![0x72; 24]].concat()
    );
    assert_eq!(
        space.read_code(0, 2 * PAGE as usize).unwrap(),
        [vec![0x31; PAGE as usize], vec![0x72; PAGE as usize]].concat()
    );
    assert_eq!(space.read_code(2 * PAGE - 8, 40).unwrap(), vec![0x72; 8]);
    assert_eq!(
        space.read_code(2 * PAGE, 1).unwrap_err().raw_os_error(),
        Some(libc::EACCES)
    );
    unsafe { space.unmap(2 * PAGE, PAGE) }.unwrap();
    assert_eq!(space.read_code(2 * PAGE - 8, 40).unwrap(), vec![0x72; 8]);
    assert_eq!(
        space.read_code(2 * PAGE, 1).unwrap_err().raw_os_error(),
        Some(libc::EFAULT)
    );
    assert_eq!(space.read_code(CAPACITY - 8, 32).unwrap(), vec![0xb5; 8]);
    assert_eq!(
        Fixture::guest_permissions(&space, 0).as_deref(),
        Some("r--p")
    );
}

#[test]
fn execute_only_sources_are_reported_without_native_reads() {
    let mut space = Fixture::empty();
    Fixture::anonymous(&mut space, 0, PAGE, RX);
    Fixture::anonymous(&mut space, PAGE, PAGE, libc::PROT_EXEC);
    assert_eq!(
        space.read_code(PAGE, 8).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(space.read_code(PAGE - 3, 8).unwrap(), vec![0; 3]);
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("---p")
    );
}

#[test]
fn native_code_bitmap_reads_set_clear_and_cross_page_ranges() {
    use crate::bootstrap::DescriptorKind;
    use asl_abi_shim::{
        EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64, ExecutionConfig,
    };
    use zerocopy::IntoBytes;

    let bitmap = EXECUTION_IMAGE_SIZE as u64;
    let cfg = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        native_code_bitmap: bitmap,
        native_code_va_limit: 4 * PAGE,
        ..ExecutionConfig::default()
    };
    let image = rustix::fs::memfd_create(c"shim-exec", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&image, EXECUTION_IMAGE_SIZE as u64).unwrap();
    rustix::io::pwrite(&image, cfg.as_bytes(), EXECUTION_CONFIG as u64).unwrap();
    let table = Arc::new(Table::default());
    table
        .updated(Update {
            base_revision: 0,
            revision: 1,
            descriptors: vec![(1, 0, DescriptorKind::ExecutionImage as i32)],
            upsert: vec![(10, 1)],
            removed: Vec::new(),
            retired: Vec::new(),
            files: vec![image],
        })
        .unwrap();
    let mut space = Fixture::space(table);
    // SAFETY: 夹具独占窗口。
    unsafe {
        space.map(Fixture::arguments(
            0,
            EXECUTION_IMAGE_SIZE as u64,
            RX,
            SHARED,
            0,
        ))
    }
    .unwrap();
    Fixture::anonymous(&mut space, bitmap, PAGE, RW);
    // 置位第 3 页与第 5 页，但 native_code_va_limit = 4 * PAGE 截断第 5 页。
    Fixture::store(space.guest_host_va(bitmap), (1u8 << 3) | (1u8 << 5));
    assert!(space.is_native_code(3 * PAGE).unwrap());
    assert!(!space.is_native_code(2 * PAGE).unwrap());
    assert!(!space.is_native_code(4 * PAGE).unwrap());
    assert!(!space.is_native_code(5 * PAGE).unwrap());
    assert!(space.range_has_native_code(2 * PAGE + 0xff0, 0x20).unwrap());
    assert!(!space.range_has_native_code(2 * PAGE, PAGE).unwrap());
}
