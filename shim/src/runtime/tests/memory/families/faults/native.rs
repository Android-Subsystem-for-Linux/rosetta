//! 独立子进程执行原生指令并保存内核故障现场与全部可访问字节。
use super::super::native as oracle;
use super::*;
use std::{
    fs::OpenOptions,
    os::fd::AsRawFd,
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};

static OUTPUT: AtomicI32 = AtomicI32::new(-1);
static BASE: AtomicU64 = AtomicU64::new(0);
static PAGE: AtomicU64 = AtomicU64::new(0);
static INSTRUCTION: AtomicU64 = AtomicU64::new(0);
const MAGIC: u64 = 0x5349_4d44_5041_4952;

unsafe extern "C" fn capture(signal: i32, info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
    let Ok(native) = crate::runtime::context::SignalContext::new(context).capture() else {
        unsafe { libc::_exit(91) }
    };
    let base = BASE.load(Ordering::Relaxed);
    let mut header = [0u64; 16];
    header[..8].copy_from_slice(&[
        MAGIC,
        signal as u64,
        unsafe { (*info).si_code } as u64,
        (unsafe { (*info).si_addr() } as u64).wrapping_sub(base),
        native.gpr[0].wrapping_sub(base),
        native.gpr[1],
        native.gpr[2],
        native.flags & 0xf000_0000,
    ]);
    for (index, bytes) in native.q[..2]
        .iter()
        .flat_map(|q| q.as_chunks::<8>().0)
        .enumerate()
    {
        header[8 + index] = u64::from_ne_bytes(*bytes);
    }
    header[12] = native.pc;
    header[13] = INSTRUCTION.load(Ordering::Relaxed);
    header[14] = native.syndrome.unwrap_or(0);
    header[15] = u64::from(native.syndrome.is_some());
    let fd = OUTPUT.load(Ordering::Relaxed);
    let header_size = core::mem::size_of_val(&header);
    let page = PAGE.load(Ordering::Relaxed) as usize;
    let written_header = unsafe { libc::write(fd, header.as_ptr().cast(), header_size) };
    let written_page = unsafe { libc::write(fd, (base as *const u8).cast(), page) };
    unsafe {
        libc::_exit(
            if written_header == header_size as isize && written_page == page as isize {
                0
            } else {
                92
            },
        )
    };
}

#[test]
fn native_fault_child() {
    let Ok(index) = std::env::var("SHIM_PAIR_SIMD_NATIVE_FAULT") else {
        return;
    };
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("SHIM_PAIR_SIMD_NATIVE_FILE").unwrap())
        .unwrap();
    let mut window = Window::new();
    let (case, before) = cases(window.page)
        .into_iter()
        .nth(index.parse::<usize>().unwrap())
        .unwrap();
    let (mut state, pointer) = oracle::prepare(&mut window, &case, &before);
    INSTRUCTION.store(pointer as u64, Ordering::Relaxed);
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(
            directory.join(format!("pair-simd-native-{index}.native-code")),
            unsafe { std::slice::from_raw_parts(pointer, 8) },
        )
        .unwrap();
    }
    OUTPUT.store(output.as_raw_fd(), Ordering::Relaxed);
    BASE.store(window.base as u64, Ordering::Relaxed);
    PAGE.store(window.page as u64, Ordering::Relaxed);
    for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL] {
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_flags = libc::SA_SIGINFO;
        action.sa_sigaction = capture as *const () as usize;
        unsafe {
            libc::sigfillset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    unsafe { oracle::enter(&mut state, pointer) };
    panic!("native pair/SIMD fault reference unexpectedly succeeded: {case:?}");
}

pub(super) fn reference(
    index: usize,
    page: usize,
    case: &Case,
    state: &Frame,
) -> (Vec<u64>, Vec<u8>) {
    let binary = std::env::current_exe().unwrap();
    let path = binary
        .parent()
        .unwrap()
        .join(format!("pair-simd-fault-{}-{index}", std::process::id()));
    let output = std::process::Command::new(binary)
        .args([
            "--exact",
            "runtime::tests::memory::families::faults::native::native_fault_child",
            "--test-threads=1",
        ])
        .env("SHIM_PAIR_SIMD_NATIVE_FAULT", index.to_string())
        .env("SHIM_PAIR_SIMD_NATIVE_FILE", &path)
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
    if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        let stem = format!("pair-simd-native-{index}");
        std::fs::write(directory.join(format!("{stem}.capture")), &bytes).unwrap();
        std::fs::write(
            directory.join(format!("{stem}.case")),
            format!(
                "{case:?}\nGPR={:?}\nSP={:#x}\nNZCV={:#x}\nQ={:?}\n",
                state.gpr, state.sp, state.flags, state.q
            ),
        )
        .unwrap();
    }
    assert_eq!(bytes.len(), 128 + page);
    let words: Vec<_> = bytes[..128]
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect();
    assert_eq!(words[0], MAGIC);
    assert_eq!(
        words[12], words[13],
        "native fault must occur at the intended memory instruction"
    );
    assert!(matches!(words[1] as i32, libc::SIGSEGV | libc::SIGBUS));
    (words, bytes[128..].to_vec())
}
