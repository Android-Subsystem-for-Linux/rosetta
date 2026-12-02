use super::*;

#[test]
fn priority_inheritance_matches_the_running_bionic() {
    let mut api = [0; libc::PROP_VALUE_MAX as usize];
    let mut attr = MaybeUninit::<libc::pthread_mutexattr_t>::uninit();
    // SAFETY: Bionic writes at most PROP_VALUE_MAX bytes and initializes an opaque
    // pthread attribute used only between its successful init and destroy.
    unsafe {
        assert!(
            libc::__system_property_get(c"ro.build.version.sdk".as_ptr(), api.as_mut_ptr()) > 0
        );
        let level: u32 = CStr::from_ptr(api.as_ptr())
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(libc::pthread_mutexattr_init(attr.as_mut_ptr()), 0);
        let inherit = native::PTHREAD_PRIO_INHERIT as c_int;
        let result = rosetta_pa_mutexattr_setprotocol(attr.as_mut_ptr().cast(), inherit);
        if level >= 28 {
            assert_eq!(result, 0);
            let get = bionic()
                .unwrap()
                .pthread_mutexattr_getprotocol
                .as_ref()
                .unwrap();
            let mut active = 0;
            assert_eq!(get(attr.as_ptr(), &mut active), 0);
            assert_eq!(active, inherit);
        } else {
            assert_eq!(result, libc::ENOTSUP);
        }
        assert_eq!(
            rosetta_pa_mutexattr_setprotocol(attr.as_mut_ptr().cast(), 0),
            0
        );
        assert_eq!(libc::pthread_mutexattr_destroy(attr.as_mut_ptr()), 0);
    }
}

#[test]
fn stack_capture_and_symbolization_use_the_libc_allocation_contract() {
    let mut frames = [ptr::null_mut(); 8];
    // SAFETY: the capture buffer has eight slots; the known function addresses belong
    // to Bionic. backtrace_symbols returns a single allocation released after both reads.
    unsafe {
        let used = rosetta_pa_backtrace(frames.as_mut_ptr(), frames.len() as i32);
        assert!((1..=frames.len() as i32).contains(&used));
        assert!(!frames[0].is_null());
        let named = [
            libc::pthread_mutex_init as *mut c_void,
            libc::pthread_mutex_destroy as *mut c_void,
        ];
        let symbols = rosetta_pa_backtrace_symbols(named.as_ptr(), named.len() as i32);
        assert!(!symbols.is_null());
        for (i, function) in ["pthread_mutex_init", "pthread_mutex_destroy"]
            .iter()
            .enumerate()
        {
            let name = CStr::from_ptr(*symbols.add(i)).to_string_lossy();
            assert!(
                name.contains("libc.so") && name.contains(function),
                "{name}"
            );
        }
        libc::free(symbols.cast());
    }
}
