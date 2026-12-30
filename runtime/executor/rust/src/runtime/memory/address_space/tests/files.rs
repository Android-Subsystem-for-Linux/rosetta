use super::*;

/// Sentry 建立的执行映像：16 KiB 只读文件，配置在 EXECUTION_CONFIG 处。
fn execution_image(config: asl_abi_shim::ExecutionConfig) -> OwnedFd {
    use asl_abi_shim::{EXECUTION_CONFIG, EXECUTION_IMAGE_SIZE};
    use zerocopy::IntoBytes;
    let file =
        rustix::fs::memfd_create(c"shim-execution", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&file, EXECUTION_IMAGE_SIZE as u64).unwrap();
    rustix::io::pwrite(&file, config.as_bytes(), EXECUTION_CONFIG as u64).unwrap();
    file
}

#[test]
fn execution_images_bind_one_config_until_the_window_is_returned() {
    use crate::{bootstrap::DescriptorKind, execution::ExecutionEntry, source::Isa};
    use asl_abi_shim::{
        EXECUTION_CALL, EXECUTION_CALLBACK_RETURN, EXECUTION_ENTER_PACKED, EXECUTION_IMAGE_SIZE,
        EXECUTION_ISA_X64, EXECUTION_RETURN, EXECUTION_SYSCALL_RESTART, EXECUTION_SYSCALL_RESUME,
        ExecutionConfig,
    };
    let image_size = EXECUTION_IMAGE_SIZE as u64;
    let first = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        nan_mode: 0,
        round_mode: 0,
        bridge_cache: 0,
        ..ExecutionConfig::default()
    };
    let second = ExecutionConfig {
        nan_mode: 1,
        native_code_bitmap: image_size,
        native_code_va_limit: CAPACITY,
        ..first
    };
    let table = Arc::new(Table::default());
    table
        .updated(Update {
            base_revision: 0,
            revision: 1,
            descriptors: vec![
                (1, 0, DescriptorKind::ExecutionImage as i32),
                (2, 1, DescriptorKind::ExecutionImage as i32),
            ],
            upsert: vec![(10, 1), (11, 2)],
            removed: Vec::new(),
            retired: Vec::new(),
            files: vec![execution_image(first), execution_image(second)],
        })
        .unwrap();
    let mut space = Fixture::space(table);
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    // SAFETY: 夹具独占窗口，尚无执行者或借用视图。
    unsafe { space.map(Fixture::arguments(0, image_size, rx, SHARED, 0)) }.unwrap();
    let enter = space.execution_entry(0, Isa::A64).unwrap().unwrap();
    assert_eq!(
        (
            enter.entry,
            enter.image,
            enter.nan_mode,
            enter.round_mode,
            enter.bridge_cache
        ),
        (
            ExecutionEntry::Enter,
            0,
            first.nan_mode,
            first.round_mode,
            first.bridge_cache
        )
    );
    assert_eq!(space.execution_config(), Some(&first));
    let ret = space
        .execution_entry(EXECUTION_RETURN as u64, Isa::A64)
        .unwrap()
        .unwrap();
    assert_eq!(ret.entry, ExecutionEntry::Return);
    let cb_ret = space
        .execution_entry(EXECUTION_CALLBACK_RETURN as u64, Isa::X64)
        .unwrap()
        .unwrap();
    assert_eq!(cb_ret.entry, ExecutionEntry::CallbackReturn);
    assert!(
        space
            .execution_entry(EXECUTION_CALLBACK_RETURN as u64, Isa::A64)
            .unwrap()
            .is_none()
    );
    // 二元分区：bitmap == 0 时绝不绑定 EXECUTION_ENTER_PACKED。
    assert!(
        space
            .execution_entry(EXECUTION_ENTER_PACKED as u64, Isa::A64)
            .unwrap()
            .is_none()
    );
    assert!(space.execution_entry(28, Isa::A64).unwrap().is_none());
    assert!(space.execution_entry(0, Isa::X64).unwrap().is_none());
    // SAFETY: 与上述映射相同，全部编辑在夹具独占期间执行。
    unsafe {
        Fixture::errno(
            space.map([image_size, image_size, rx as u64, SHARED as u64, 11, 0]),
            libc::EINVAL,
        );
        space.unmap(0, CAPACITY).unwrap();
        space
            .map([0, image_size, rx as u64, SHARED as u64, 11, 0])
            .unwrap();
    }
    assert_eq!(space.execution_config(), Some(&second));
    let second_enter = space.execution_entry(0, Isa::A64).unwrap().unwrap();
    assert_eq!(
        (
            second_enter.nan_mode,
            second_enter.native_code_bitmap,
            second_enter.native_code_va_limit
        ),
        (
            second.nan_mode,
            second.native_code_bitmap,
            second.native_code_va_limit
        )
    );
    // 二元分区：bitmap != 0 时仅绑定 Enter 与 EnterPacked，bridge/syscall/callback 入口全为 None。
    assert_eq!(
        space
            .execution_entry(EXECUTION_ENTER_PACKED as u64, Isa::A64)
            .unwrap()
            .unwrap()
            .entry,
        ExecutionEntry::EnterPacked
    );
    for (offset, isa) in [
        (EXECUTION_RETURN, Isa::A64),
        (EXECUTION_SYSCALL_RESTART, Isa::A64),
        (EXECUTION_SYSCALL_RESUME, Isa::A64),
        (EXECUTION_CALL, Isa::A64),
        (EXECUTION_CALLBACK_RETURN, Isa::X64),
    ] {
        assert!(
            space.execution_entry(offset as u64, isa).unwrap().is_none(),
            "offset={offset} must not bind when native_code_bitmap != 0"
        );
    }
}

#[test]
fn native_code_bitmap_validates_window_bounds() {
    use crate::bootstrap::DescriptorKind;
    use asl_abi_shim::{EXECUTION_IMAGE_SIZE, EXECUTION_ISA_X64, ExecutionConfig};

    let image_size = EXECUTION_IMAGE_SIZE as u64;
    let ok_cfg = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        native_code_bitmap: image_size,
        ..ExecutionConfig::default()
    };
    let bad_cfg = ExecutionConfig {
        isa: EXECUTION_ISA_X64,
        native_code_bitmap: CAPACITY,
        ..ExecutionConfig::default()
    };
    let table = Arc::new(Table::default());
    table
        .updated(Update {
            base_revision: 0,
            revision: 1,
            descriptors: vec![
                (1, 0, DescriptorKind::ExecutionImage as i32),
                (2, 1, DescriptorKind::ExecutionImage as i32),
            ],
            upsert: vec![(10, 1), (11, 2)],
            removed: Vec::new(),
            retired: Vec::new(),
            files: vec![execution_image(ok_cfg), execution_image(bad_cfg)],
        })
        .unwrap();
    let mut space = Fixture::space(table);
    let rx = libc::PROT_READ | libc::PROT_EXEC;
    // SAFETY: 夹具独占窗口。
    unsafe {
        Fixture::errno(
            space.map([0, image_size, rx as u64, SHARED as u64, 11, 0]),
            libc::EINVAL,
        );
        space
            .map([0, image_size, rx as u64, SHARED as u64, 10, 0])
            .unwrap();
    }
    // 稀疏未映射的位图页按 false 处理，不报错。
    assert!(!space.is_native_code(3 * PAGE).unwrap());
}

#[test]
fn split_offsets_and_retired_fd_live_exactly_until_the_last_mapping_drops() {
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let resource = table.get(10).unwrap();
    let weak = Arc::downgrade(&resource);
    let fd = resource.file().as_raw_fd();
    drop(resource);
    let mut space = Fixture::space(Arc::clone(&table));
    unsafe { space.map(Fixture::arguments(0, 3 * PAGE, RW, SHARED, PAGE)) }.unwrap();
    unsafe { space.protect(PAGE, PAGE, libc::PROT_READ) }.unwrap();
    assert_eq!(
        Fixture::entries(&space),
        vec![
            (0..PAGE, PAGE, RW),
            (PAGE..2 * PAGE, 2 * PAGE, libc::PROT_READ),
            (2 * PAGE..3 * PAGE, 3 * PAGE, RW)
        ]
    );
    for index in 0..3 {
        assert_eq!(
            Fixture::byte(space.guest_host_va(index * PAGE)),
            index as u8 + 2
        );
    }
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    Fixture::retired(&table);
    assert_eq!(table.resource_count(), 0);
    assert_eq!(
        table.get(10).err().unwrap().raw_os_error(),
        Some(libc::EBADF)
    );
    for address in [0, 2 * PAGE] {
        let mapping = space.mapping(address).unwrap().unwrap();
        assert_eq!(mapping.offset, address + PAGE);
        assert!(Arc::ptr_eq(
            mapping.resource.unwrap(),
            &weak.upgrade().unwrap()
        ));
    }
    assert!(space.mapping(PAGE).unwrap().unwrap().resource.is_none());
    unsafe { space.unmap(0, PAGE) }.unwrap();
    assert!(weak.upgrade().is_some());
    assert_eq!(Fixture::byte(space.guest_host_va(2 * PAGE)), 4);
    unsafe { space.unmap(2 * PAGE, PAGE) }.unwrap();
    assert!(weak.upgrade().is_none());
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EBADF));
    assert_eq!(Fixture::byte(space.guest_host_va(PAGE)), 0);
}

#[test]
fn shared_writes_change_the_file_while_private_dirty_pages_remain_private() {
    let file = Fixture::opened(3, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let table = Fixture::table(file);
    let mut space = Fixture::space(Arc::clone(&table));
    unsafe { space.map(Fixture::arguments(0, PAGE, RW, PRIVATE, PAGE)) }.unwrap();
    unsafe { space.map(Fixture::arguments(PAGE, PAGE, RW, SHARED, PAGE)) }.unwrap();
    Fixture::store(space.guest_host_va(11), 0xa1);
    assert_eq!(Fixture::byte(space.guest_host_va(PAGE + 11)), 2);
    Fixture::store(space.guest_host_va(PAGE + 11), 0xb2);
    assert_eq!(Fixture::byte(space.guest_host_va(11)), 0xa1);
    let mut expected: Vec<u8> = (1..=3)
        .flat_map(|value| vec![value; PAGE as usize])
        .collect();
    expected[PAGE as usize + 11] = 0xb2;
    let mut actual = vec![0; expected.len()];
    let resource = table.get(10).unwrap();
    assert_eq!(
        rustix::io::pread(resource.file(), &mut actual, 0).unwrap(),
        actual.len()
    );
    assert_eq!(actual, expected);
    assert_eq!(
        Fixture::guest_permissions(&space, 0).as_deref(),
        Some("rw-p")
    );
    assert_eq!(
        Fixture::guest_permissions(&space, PAGE).as_deref(),
        Some("rw-s")
    );
    drop(resource);
    drop(table);
    assert_eq!(Fixture::byte(space.guest_host_va(11)), 0xa1);
    assert_eq!(Fixture::byte(space.guest_host_va(PAGE + 11)), 0xb2);
}
