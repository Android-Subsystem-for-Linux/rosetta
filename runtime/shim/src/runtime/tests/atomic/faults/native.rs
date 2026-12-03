//! 独立进程捕获原生 CAS 的真实同步异常；不安装测试版 runtime handler。
use super::*;
use std::{
    fs::OpenOptions,
    mem::size_of_val,
    os::fd::AsRawFd,
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};

static OUTPUT: AtomicI32 = AtomicI32::new(-1);
static BASE: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn capture(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
    let Ok(native) = crate::runtime::context::SignalContext::new(context).capture() else {
        unsafe { libc::_exit(90) }
    };
    let word = unsafe { (native.pc as *const u32).read() };
    let packet = [
        signal as u64,
        unsafe { (*info).si_code } as u64,
        (unsafe { (*info).si_addr() } as u64).wrapping_sub(BASE.load(Ordering::Relaxed)),
        native.gpr[0],
        u64::from(word),
        native.syndrome.unwrap_or(0),
        u64::from(native.syndrome.is_some()),
    ];
    let size = size_of_val(&packet);
    let written =
        unsafe { libc::write(OUTPUT.load(Ordering::Relaxed), packet.as_ptr().cast(), size) };
    unsafe {
        libc::_exit(
            if written == size as isize && word & 0x3fa0_7c00 == 0x08a0_7c00 {
                0
            } else {
                91
            },
        )
    };
}

#[test]
fn capture_child() {
    let Ok(arguments) = std::env::var("SHIM_CAS_FAULT") else {
        return;
    };
    let fields: Vec<u64> = arguments
        .split(':')
        .map(|part| part.parse().unwrap())
        .collect();
    assert_eq!(fields.len(), 3);
    let mut window = Window::new(fields[0] as u32);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("SHIM_CAS_FAULT_FILE").unwrap())
        .unwrap();
    OUTPUT.store(file.as_raw_fd(), Ordering::Relaxed);
    BASE.store(window.base(), Ordering::Relaxed);
    for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL] {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = capture as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigfillset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    let case = Case {
        size: fields[1] as u32,
        acquire: true,
        release: true,
        expected: 0,
        desired: 1,
        base: 2,
    };
    window.arm();
    let result = Native::compare(case, fields[2], DESIRED, window.base() + window.offset());
    let packet = [0u64, 0, 0, result, 0, 0, 0];
    assert_eq!(
        unsafe {
            libc::write(
                file.as_raw_fd(),
                packet.as_ptr().cast(),
                size_of_val(&packet),
            )
        },
        size_of_val(&packet) as isize
    );
}

pub(super) fn reference(kind: u32, size: u32, expected: u64) -> Vec<u64> {
    let binary = std::env::current_exe().unwrap();
    let path = binary.parent().unwrap().join(format!(
        "cas-fault-{}-{kind}-{size}-{expected}",
        std::process::id()
    ));
    let output = std::process::Command::new(binary)
        .args([
            "--exact",
            "runtime::tests::atomic::faults::native::capture_child",
            "--test-threads=1",
        ])
        .env("SHIM_CAS_FAULT", format!("{kind}:{size}:{expected}"))
        .env("SHIM_CAS_FAULT_FILE", &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?} {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(bytes.len(), 56);
    let words: Vec<_> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect();
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        std::fs::write(
            std::path::Path::new(&directory)
                .join(format!("cas-native-fault-{kind}-{size}-{expected}.capture")),
            &bytes,
        )
        .unwrap();
    }
    words
}
