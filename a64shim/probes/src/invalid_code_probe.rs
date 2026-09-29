//! 设备探针：窗口外代码目标必须在完整 guest 寄存器现场下故障。

use core::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

use a64shim::cbinding::gum;
use crate::ndk_log;

const CODE_G: u64 = 0x10000;
static FAULT_SOURCE: AtomicU64 = AtomicU64::new(0);
static FAULT_TARGET: AtomicU64 = AtomicU64::new(0);
static EXPECTED_SOURCE: AtomicU64 = AtomicU64::new(0);
static EXPECTED_TARGET: AtomicU64 = AtomicU64::new(0);
static EXPECTED_X3: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn note_invalid_target(source: u64, target: u64, _data: *mut c_void) {
    FAULT_SOURCE.store(source, Ordering::Release);
    FAULT_TARGET.store(target, Ordering::Release);
}

#[unsafe(naked)]
unsafe extern "C" fn guest_invalid(_a: u64, _b: u64, _c: u64, _target: u64) {
    core::arch::naked_asm!("movz x16, #0x1234", "movz x17, #0x5678", "br x3", "1: b 1b",);
}

unsafe extern "C" fn on_fault(details: *mut gum::GumExceptionDetails, _data: *mut c_void) -> i32 {
    if details.is_null() {
        return 0;
    }
    let cpu = unsafe { &(*details).context };
    let ok = unsafe { (*details).type_ } == 7
        && cpu.x[3] == EXPECTED_X3.load(Ordering::Acquire)
        && cpu.x[16] == 0x1234
        && cpu.x[17] == 0x5678
        && FAULT_SOURCE.load(Ordering::Acquire) == EXPECTED_SOURCE.load(Ordering::Acquire)
        && FAULT_TARGET.load(Ordering::Acquire) == EXPECTED_TARGET.load(Ordering::Acquire);
    let output = if ok {
        b"INVALID_CODE_PASS\n".as_slice()
    } else {
        b"INVALID_CODE_FAIL\n".as_slice()
    };
    unsafe {
        libc::write(1, output.as_ptr().cast(), output.len());
        ndk_log::__android_log_write(
            4,
            c"RosettaGumNative".as_ptr(),
            if ok {
                c"INVALID_CODE_PASS"
            } else {
                c"INVALID_CODE_FAIL"
            }
            .as_ptr(),
        );
        libc::_exit(if ok { 0 } else { 2 });
    }
}

fn run_at(base: u64, size: usize, direct: bool, fallthrough: bool, logical_start: u64) -> ! {
    assert!(!(direct && fallthrough));
    assert!(base != 0 && size >= 8192);
    unsafe { gum::gum_init_embedded() };
    assert_ne!(unsafe { gum::gum_stalker_is_supported() }, 0);
    let page_g = if direct || fallthrough {
        size as u64 - 4096
    } else {
        CODE_G
    };
    let code_g = if fallthrough {
        size as u64 - 12
    } else {
        page_g
    };
    let invalid_offset = if direct || fallthrough {
        size as u64
    } else {
        size as u64 + CODE_G
    };
    let invalid_g = logical_start + invalid_offset;
    EXPECTED_TARGET.store(invalid_g, Ordering::Release);
    EXPECTED_X3.store(
        if direct || fallthrough { 0 } else { invalid_g },
        Ordering::Release,
    );
    let code = unsafe {
        libc::mmap(
            (base + page_g) as *mut c_void,
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    assert_eq!(code as u64, base + page_g);
    EXPECTED_SOURCE.store(base + code_g + 8, Ordering::Release);
    let code_at = (base + code_g) as *mut u32;
    unsafe {
        ptr::copy_nonoverlapping(
            guest_invalid as *const u32,
            code_at,
            if direct || fallthrough { 2 } else { 4 },
        );
        if direct {
            code_at.add(2).write(0x1400_03fe);
        } else if fallthrough {
            code_at.add(2).write(0xd503_201f);
        }
    };
    assert_eq!(
        unsafe { libc::mprotect(code, 4096, libc::PROT_READ | libc::PROT_EXEC) },
        0
    );
    let stalker = unsafe { gum::gum_stalker_new() };
    assert!(!stalker.is_null());
    let mapping = gum::GumStalkerCodeAddressMapping {
        logical_base: logical_start,
        native_base: base,
        size: size as u64,
    };
    assert_ne!(
        unsafe { gum::gum_stalker_set_code_address_mapping(stalker, &mapping) },
        0
    );
    assert_ne!(
        unsafe {
            gum::gum_stalker_set_code_address_fault_observer(
                stalker,
                Some(note_invalid_target),
                ptr::null_mut(),
            )
        },
        0
    );
    let exceptor = unsafe { gum::gum_exceptor_obtain() };
    assert!(!exceptor.is_null());
    unsafe { gum::gum_exceptor_add(exceptor, Some(on_fault), ptr::null_mut()) };
    unsafe { gum::gum_stalker_follow_me(stalker, ptr::null_mut(), ptr::null_mut()) };
    let entry: unsafe extern "C" fn(u64, u64, u64, u64) =
        unsafe { core::mem::transmute((base + code_g) as usize) };
    unsafe { entry(0, 0, 0, if direct || fallthrough { 0 } else { invalid_g }) };
    panic!("越界目标探针意外返回")
}

pub fn run_invalid_code_probe(direct: bool, fallthrough: bool, logical_start: u64) -> ! {
    let name = b"invalid-code-floor\0";
    let fd =
        unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) as i32 };
    assert!(fd >= 0);
    let size = 16usize << 30;
    let floor = unsafe {
        libc::mmap(
            ptr::null_mut(),
            size,
            libc::PROT_NONE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    assert_ne!(floor, libc::MAP_FAILED);
    run_at(floor as u64, size, direct, fallthrough, logical_start)
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_github_rosetta_gumprobe_OffsetProbeService_runCodeMapFaultNative(
    _env: *mut c_void,
    _class: *mut c_void,
    base: i64,
) {
    assert!(base > 0);
    let worker = std::thread::Builder::new()
        .name("gum-code-map-fault".into())
        .spawn(move || run_at(base as u64, 256usize << 30, false, false, 0))
        .expect("Gum 越界探针原生线程启动失败");
    let _ = worker.join();
    panic!("Gum 越界探针原生线程意外返回")
}
