use super::*;
use crate::runtime::{files::Table, syscall::Message};
use std::sync::Arc;

#[test]
fn exact_shared_permissions_and_complete_pages_are_required() {
    assert!(Fixture::new().message().is_ok());
    for (address, protection) in [
        (STUB, libc::PROT_READ | libc::PROT_WRITE),
        (STUB, libc::PROT_READ | libc::PROT_EXEC),
        (STUB + PAGE, libc::PROT_READ),
        (STUB + PAGE, libc::PROT_NONE),
    ] {
        let mut fixture = Fixture::new();
        unsafe { fixture.space.protect(address, PAGE, protection) }.unwrap();
        Fixture::invalid(fixture.message());
        let original = if address == STUB {
            libc::PROT_READ
        } else {
            libc::PROT_READ | libc::PROT_WRITE
        };
        unsafe { fixture.space.protect(address, PAGE, original) }.unwrap();
        assert!(fixture.message().is_ok());
    }
    let mut fixture = Fixture::new();
    fixture.map(STUB, libc::PROT_READ, libc::MAP_PRIVATE, 0);
    Fixture::invalid(fixture.message());
    fixture.map(STUB, libc::PROT_READ, libc::MAP_SHARED, 0);
    assert!(fixture.message().is_ok());
    let mut fixture = Fixture::new();
    unsafe { fixture.space.unmap(STUB + PAGE, PAGE) }.unwrap();
    Fixture::invalid(fixture.message());
    fixture.map(
        STUB + PAGE,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_SHARED,
        PAGE,
    );
    assert!(fixture.message().is_ok());
}

#[test]
fn wrong_source_offsets_and_nonzero_initial_sequence_are_rejected() {
    let mut fixture = Fixture::new();
    fixture.map(STUB, libc::PROT_READ, libc::MAP_SHARED, PAGE);
    Fixture::invalid(fixture.message());
    fixture.map(STUB, libc::PROT_READ, libc::MAP_SHARED, 0);
    fixture.map(
        STUB + PAGE,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_SHARED,
        2 * PAGE,
    );
    Fixture::invalid(fixture.message());
    fixture.map(
        STUB + PAGE,
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_SHARED,
        PAGE,
    );
    let other =
        rustix::fs::memfd_create(c"shim-syscall-wrong", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&other, 4 * PAGE).unwrap();
    let other_table = Table::seeded(20, 2, Arc::new(other)).unwrap();
    let wrong = other_table.get(20).unwrap();
    Fixture::invalid(unsafe { Message::new(&mut fixture.space, STUB, &wrong, 0) });
    fixture.peer.state().store(1, Ordering::SeqCst);
    Fixture::invalid(fixture.message());
    fixture.peer.state().store(0, Ordering::SeqCst);
    assert!(fixture.message().is_ok());
}

#[test]
fn overflowing_unaligned_and_short_file_views_are_rejected() {
    let mut fixture = Fixture::new();
    for (address, offset) in [
        (STUB + 1, 0),
        (STUB, 1),
        (STUB, u64::MAX - PAGE + 1),
        (u64::MAX - PAGE + 1, 0),
        (STUB, 3 * PAGE),
    ] {
        Fixture::invalid(unsafe {
            Message::new(&mut fixture.space, address, &fixture.resource, offset)
        });
    }
    // 没有 view/线程存活时才缩短，构造器必须在访问短文件页之前拒绝。
    rustix::fs::ftruncate(fixture.resource.file(), PAGE).unwrap();
    Fixture::invalid(fixture.message());
}

#[test]
fn successful_message_pins_both_pages_without_relying_on_the_view_to_stay_alive() {
    let mut fixture = Fixture::new();
    {
        let _message = fixture.message().unwrap();
    }
    let before = fixture.peer.bytes();
    for address in [STUB, STUB + PAGE] {
        let errors = [
            unsafe { fixture.space.protect(address, PAGE, libc::PROT_NONE) },
            unsafe { fixture.space.unmap(address, PAGE) },
            unsafe {
                fixture.space.map([
                    address,
                    PAGE,
                    libc::PROT_READ as u64,
                    (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                    10,
                    0,
                ])
            }
            .map(|_| ()),
        ];
        for result in errors {
            assert_eq!(
                result.unwrap_err().original().raw_os_error(),
                Some(libc::EBUSY)
            );
        }
        let mapping = fixture.space.mapping(address).unwrap().unwrap();
        assert_eq!(mapping.offset, address - STUB);
        assert_eq!(mapping.flags & libc::MAP_SHARED, libc::MAP_SHARED);
        assert_eq!(
            mapping.protection,
            if address == STUB {
                libc::PROT_READ
            } else {
                libc::PROT_READ | libc::PROT_WRITE
            }
        );
    }
    assert_eq!(fixture.peer.bytes(), before);
    assert!(
        fixture.message().is_ok(),
        "a repeated valid pin is idempotent"
    );
}
