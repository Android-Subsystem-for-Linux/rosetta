use super::*;

#[test]
fn successful_views_keep_queue_and_context_pages_stable_until_retirement() {
    let fixture = Fixture::new();
    let _queue = fixture.queue().unwrap();
    for address in [Q_LOGICAL, CTX_LOGICAL, CTX_LOGICAL + CTX_BYTES - PAGE] {
        let mut space = fixture.space.lock().unwrap();
        let host = space.host_address(address, PAGE).unwrap();
        let before = unsafe { (host as *const [u8; PAGE as usize]).read_volatile() };
        let errors = [
            unsafe { space.protect(address, PAGE, libc::PROT_NONE) },
            unsafe { space.unmap(address, PAGE) },
            unsafe {
                space.map([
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
        assert_eq!(
            unsafe { (host as *const [u8; PAGE as usize]).read_volatile() },
            before
        );
        let mapping = space.mapping(address).unwrap().unwrap();
        assert_eq!(mapping.protection, libc::PROT_READ | libc::PROT_WRITE);
        assert_eq!(
            mapping.offset + address - mapping.range.start,
            address - STUB
        );
    }
}
