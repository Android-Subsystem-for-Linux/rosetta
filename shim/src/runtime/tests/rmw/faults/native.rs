//! 原始 RMW 代码页的独立进程故障现场；不调用 DBT 或 recovery 求答案。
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
    let Ok(state) = crate::runtime::context::SignalContext::new(context).capture() else {
        unsafe { libc::_exit(90) }
    };
    let word = unsafe { (state.pc as *const u32).read() };
    let packet = [
        signal as u64,
        unsafe { (*info).si_code } as u64,
        (unsafe { (*info).si_addr() } as u64).wrapping_sub(BASE.load(Ordering::Relaxed)),
        state.gpr[0],
        u64::from(word),
        state.syndrome.unwrap_or(0),
        u64::from(state.syndrome.is_some()),
    ];
    let size = size_of_val(&packet);
    let written =
        unsafe { libc::write(OUTPUT.load(Ordering::Relaxed), packet.as_ptr().cast(), size) };
    unsafe {
        libc::_exit(
            if written == size as isize && word & 0x3f20_0c00 == 0x3820_0000 {
                0
            } else {
                91
            },
        )
    };
}

#[test]
fn capture_child() {
    let Ok(arguments) = std::env::var("SHIM_RMW_NATIVE_FAULT") else {
        return;
    };
    let fields: Vec<u64> = arguments
        .split(':')
        .map(|value| value.parse().unwrap())
        .collect();
    assert_eq!(fields.len(), 6);
    let case = Case {
        kind: OPERATIONS[fields[0] as usize],
        size: fields[1] as u32,
        acquire: true,
        release: true,
        source: if fields[3] != 0 { 0 } else { 1 },
        destination: 0,
        base: 2,
    };
    let mut window = Window::new(fields[2] as u32);
    // EOF must not remove the oracle's own text: its code is an independent mapping.
    let mut text = Reservation::new(window.page).unwrap();
    text.protect(0, window.page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    let code = unsafe { Native::prepare(text.base(), window.page, case) };
    let mut observed = super::super::native::Observation {
        result: fields[4],
        source: fields[5],
        address: window.base() + window.offset(),
        flags: 0xb000_0000,
    };
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(std::env::var("SHIM_RMW_NATIVE_FILE").unwrap())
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
    window.arm();
    unsafe { Native::enter(&mut observed, code) };
    let packet = [0u64, 0, 0, observed.result, 0, 0, 0];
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

pub(super) fn reference(index: usize, size: u32, kind: u32, case: Case, state: &Frame) -> Vec<u64> {
    let binary = std::env::current_exe().unwrap();
    let path = binary.parent().unwrap().join(format!(
        "rmw-native-{}-{index}-{size}-{}-{}-{}",
        std::process::id(),
        case.source,
        case.destination,
        case.base
    ));
    let output = std::process::Command::new(binary)
        .args([
            "--exact",
            "runtime::tests::rmw::faults::native::capture_child",
            "--test-threads=1",
        ])
        .env(
            "SHIM_RMW_NATIVE_FAULT",
            format!(
                "{index}:{size}:{kind}:{}:{}:{}",
                u8::from(case.source == case.destination),
                Case::read(state, case.destination),
                Case::read(state, case.source)
            ),
        )
        .env("SHIM_RMW_NATIVE_FILE", &path)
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
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect()
}
