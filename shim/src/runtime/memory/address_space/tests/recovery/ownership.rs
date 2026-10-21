use super::*;

#[test]
#[ignore = "requires F_SEAL_WRITE late mmap failure and MAP_FIXED_NOREPLACE support"]
fn reacquire_collision_makes_the_space_unusable_without_unmapping_a_foreign_page() {
    if Fixture::isolated(
        "SHIM_ADDRESS_COLLISION_CHILD",
        "runtime::memory::address_space::tests::recovery::ownership::reacquire_collision_makes_the_space_unusable_without_unmapping_a_foreign_page",
    ) {
        return;
    }
    let file = Fixture::sealed();
    Fixture::require_native_seal_unmaps_the_whole_target(&file);
    let table = Fixture::table(file);
    let resource = table.get(10).unwrap();
    let mut space = Fixture::space(table);
    let base = space.window_base().unwrap();
    Fixture::anonymous(&mut space, 0, 4 * PAGE, RW);
    // 在与生产 map 相同的唯一 owner 上真正执行原生失败，再制造真实竞争。
    // 从 take 起就禁止整区析构，避免后续任何断言展开误解除未知所有者的页。
    let mut owner = ManuallyDrop::new(space.guest.take().unwrap());
    let result = unsafe {
        owner.replace(
            PAGE as usize,
            2 * PAGE as usize,
            RW,
            SHARED,
            Some(resource.file().as_fd()),
            0,
        )
    };
    assert!(
        matches!(&result, Err(FixedError::NativeUpdate(error)) if error.raw_os_error() == Some(libc::EPERM))
    );
    assert!(Fixture::holes(base + PAGE, 2));
    let foreign_address = base + 2 * PAGE;
    let foreign = unsafe {
        libc::mmap(
            foreign_address as *mut libc::c_void,
            PAGE as usize,
            RW,
            libc::MAP_PRIVATE
                | libc::MAP_ANONYMOUS
                | linux_raw_sys::general::MAP_FIXED_NOREPLACE as i32,
            -1,
            0,
        )
    };
    assert_ne!(foreign, libc::MAP_FAILED);
    if foreign as u64 != foreign_address {
        // 旧内核忽略 NOREPLACE 时只清理本次返回的新映射，绝不改目标地址。
        unsafe { libc::munmap(foreign, PAGE as usize) };
        panic!("diagnostic requires MAP_FIXED_NOREPLACE support");
    }
    Fixture::store(foreign_address + 11, 0x97);
    let error = space
        .finish_fixed(
            false,
            PAGE as usize,
            2 * PAGE as usize,
            PAGE..3 * PAGE,
            owner,
            result,
        )
        .unwrap_err();
    match error {
        MappingError::Unusable { original, recovery } => {
            assert_eq!(original.raw_os_error(), Some(libc::EPERM));
            assert_eq!(recovery.raw_os_error(), Some(libc::EEXIST));
        }
        error => panic!("lost ownership must be terminal: {error}"),
    }
    for result in [
        space.window_base().map(|_| ()),
        space.capacity().map(|_| ()),
        space.host_address(0, PAGE).map(|_| ()),
        space.mapping(0).map(|_| ()),
        space.mappings().map(|_| ()),
    ] {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
    for result in [
        unsafe {
            space.map(Fixture::arguments(
                0,
                PAGE,
                RW,
                PRIVATE | libc::MAP_ANONYMOUS,
                0,
            ))
        }
        .map(|_| ()),
        unsafe { space.protect(0, PAGE, libc::PROT_READ) },
        unsafe { space.unmap(0, PAGE) },
    ] {
        assert_eq!(
            result.err().unwrap().original().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
    assert_eq!(Fixture::byte(foreign_address + 11), 0x97);
    drop(space);
    assert_eq!(Fixture::byte(foreign_address + 11), 0x97);
    assert_eq!(unsafe { libc::munmap(foreign, PAGE as usize) }, 0);
    // 放弃的 guest 残留不能无限复用，由本专用进程退出回收；foreign 自行释放。
    unsafe { libc::_exit(73) }
}
