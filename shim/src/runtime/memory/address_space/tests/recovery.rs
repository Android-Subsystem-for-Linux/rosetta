//! 仅在真实内核具备 seal 拒绝后解除整个目标区间的行为时运行；不是通用断言。
use super::*;
use crate::runtime::memory::FixedError;
use std::{mem::ManuallyDrop, os::fd::AsFd};

mod ownership;

impl Fixture {
    fn sealed() -> OwnedFd {
        let file = rustix::fs::memfd_create(
            c"shim-address-sealed",
            rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
        )
        .unwrap();
        rustix::fs::ftruncate(&file, 2 * PAGE).unwrap();
        rustix::fs::fcntl_add_seals(&file, rustix::fs::SealFlags::WRITE).unwrap();
        file
    }

    fn holes(base: u64, pages: u64) -> bool {
        let mut resident = 0u8;
        (0..pages).all(|index| {
            let result = unsafe {
                libc::mincore(
                    (base + index * PAGE) as *mut libc::c_void,
                    PAGE as usize,
                    &mut resident,
                )
            };
            result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOMEM)
        })
    }

    fn require_native_seal_unmaps_the_whole_target(file: &OwnedFd) {
        // 与 AddressSpace 使用相同 Reservation/flags/protection，先证明本内核
        // 真实发生晚期失败和整段空洞。ManuallyDrop 从实际 MAP_FIXED 前就生效。
        let mut owner = ManuallyDrop::new(Reservation::new(2 * PAGE as usize).unwrap());
        let result =
            unsafe { owner.replace(0, 2 * PAGE as usize, RW, SHARED, Some(file.as_fd()), 0) };
        assert!(
            matches!(&result, Err(FixedError::NativeUpdate(error)) if error.raw_os_error() == Some(libc::EPERM))
        );
        assert!(
            Self::holes(owner.base(), 2),
            "diagnostic requires native seal failure to unmap every target page; no skipped pass"
        );
        owner.reacquire(0, 2 * PAGE as usize).unwrap();
        drop(ManuallyDrop::into_inner(owner));
    }

    fn isolated(marker: &str, test: &str) -> bool {
        if std::env::var_os(marker).is_some() {
            return false;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                test,
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(marker, "1")
            .output()
            .unwrap();
        assert!(
            output.status.code() == Some(73),
            "{:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }
}

#[test]
#[ignore = "requires F_SEAL_WRITE mmap EPERM after the kernel unmaps the complete target"]
fn seal_failure_reacquires_the_whole_target_and_removes_its_logical_mappings() {
    if Fixture::isolated(
        "SHIM_ADDRESS_REACQUIRE_CHILD",
        "runtime::memory::address_space::tests::recovery::seal_failure_reacquires_the_whole_target_and_removes_its_logical_mappings",
    ) {
        return;
    }
    let file = Fixture::sealed();
    Fixture::require_native_seal_unmaps_the_whole_target(&file);
    let mut space = Fixture::space(Fixture::table(file));
    let base = space.window_base().unwrap();
    Fixture::anonymous(&mut space, 0, 4 * PAGE, RW);
    Fixture::store(base, 0x28);
    Fixture::store(base + 3 * PAGE, 0x83);
    Fixture::errno(
        unsafe { space.map(Fixture::arguments(PAGE, 2 * PAGE, RW, SHARED, 0)) },
        libc::EPERM,
    );
    assert_eq!(
        Fixture::entries(&space),
        vec![(0..PAGE, 0, RW), (3 * PAGE..4 * PAGE, 3 * PAGE, RW)]
    );
    assert!(space.mapping(PAGE).unwrap().is_none());
    assert!(space.mapping(2 * PAGE).unwrap().is_none());
    for offset in [PAGE, 2 * PAGE] {
        assert_eq!(Fixture::permissions(base + offset).as_deref(), Some("---p"));
    }
    assert_eq!(Fixture::byte(base), 0x28);
    assert_eq!(Fixture::byte(base + 3 * PAGE), 0x83);
    Fixture::anonymous(&mut space, PAGE, 2 * PAGE, RW);
    assert_eq!(Fixture::byte(base + PAGE), 0);
    assert_eq!(Fixture::byte(base + 2 * PAGE), 0);
    drop(space); // 成功重新取得了整段预留，析构可安全释放自身区间。
    unsafe { libc::_exit(73) }
}
