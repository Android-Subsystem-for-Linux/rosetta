use super::*;

#[test]
fn message_pins_both_pages_without_relying_on_the_view_to_stay_alive() {
    let mut fixture = Fixture::new();
    {
        let _message = fixture.message().unwrap();
    }
    let before = fixture.peer.bytes();
    for address in [STUB, STUB + PAGE, STUB + ALIGN, STUB + ALIGN + PAGE] {
        let errors = [
            unsafe { fixture.space.protect(address, PAGE, libc::PROT_READ) },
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
    }
    assert_eq!(fixture.peer.bytes(), before);
}
