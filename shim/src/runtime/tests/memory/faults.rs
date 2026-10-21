//! 与独立原生故障对照；跨页 store 的可见前缀也按设备行为核对。

use super::*;
use std::{
    fs::OpenOptions,
    os::fd::AsRawFd,
    sync::atomic::{AtomicI32, AtomicU64, Ordering},
};

struct Memory {
    base: *mut u8,
    page: usize,
}

impl Memory {
    fn new() -> Self {
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page * 3,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        let base = base.cast::<u8>();
        unsafe { std::ptr::write_bytes(base, 0x87, page * 3) };
        assert_eq!(
            unsafe { libc::mprotect(base.add(page).cast(), page, libc::PROT_NONE) },
            0
        );
        Self { base, page }
    }
    fn prefix(&self) -> u64 {
        u64::from(unsafe { self.base.add(self.page - 4).cast::<u32>().read_unaligned() })
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        assert_eq!(unsafe { libc::munmap(self.base.cast(), self.page * 3) }, 0);
    }
}

static NATIVE_OUTPUT: AtomicI32 = AtomicI32::new(-1);
static NATIVE_BASE: AtomicU64 = AtomicU64::new(0);
static NATIVE_PAGE: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn capture(signal: i32, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
    let base = NATIVE_BASE.load(Ordering::Relaxed);
    let page = NATIVE_PAGE.load(Ordering::Relaxed);
    let packet = [
        signal as u64,
        unsafe { (*info).si_code } as u64,
        (unsafe { (*info).si_addr() } as u64).wrapping_sub(base),
        u64::from(unsafe { ((base + page - 4) as *const u32).read_unaligned() }),
    ];
    let size = core::mem::size_of_val(&packet);
    let written = unsafe {
        libc::write(
            NATIVE_OUTPUT.load(Ordering::Relaxed),
            packet.as_ptr().cast(),
            size,
        )
    };
    unsafe { libc::_exit(if written == size as isize { 0 } else { 91 }) };
}

core::arch::global_asm!(
    ".text",
    ".global shim_test_native_fault_load",
    ".hidden shim_test_native_fault_load",
    "shim_test_native_fault_load: ldr x0,[x0]",
    "ret",
    ".global shim_test_native_fault_store",
    ".hidden shim_test_native_fault_store",
    "shim_test_native_fault_store: str x1,[x0]",
    "ret",
    ".global shim_test_native_fault_signed",
    ".hidden shim_test_native_fault_signed",
    "shim_test_native_fault_signed: ldrsw x0,[x0]",
    "ret",
);

#[test]
fn native_fault_child() {
    let Ok(kind) = std::env::var("SHIM_MEMORY_FAULT_KIND") else {
        return;
    };
    let kind: usize = kind.parse().unwrap();
    let offset: usize = std::env::var("SHIM_MEMORY_FAULT_ADDRESS")
        .unwrap()
        .parse()
        .unwrap();
    let value: u64 = std::env::var("SHIM_MEMORY_FAULT_VALUE")
        .unwrap()
        .parse()
        .unwrap();
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("SHIM_MEMORY_FAULT_FILE").unwrap())
        .unwrap();
    let memory = Memory::new();
    NATIVE_BASE.store(memory.base as u64, Ordering::Relaxed);
    NATIVE_PAGE.store(memory.page as u64, Ordering::Relaxed);
    NATIVE_OUTPUT.store(output.as_raw_fd(), Ordering::Relaxed);
    for signal in [libc::SIGSEGV, libc::SIGBUS] {
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = capture as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    unsafe extern "C" {
        fn shim_test_native_fault_load(address: u64, value: u64);
        fn shim_test_native_fault_store(address: u64, value: u64);
        fn shim_test_native_fault_signed(address: u64, value: u64);
    }
    let instruction = [
        shim_test_native_fault_load,
        shim_test_native_fault_store,
        shim_test_native_fault_signed,
    ][kind];
    unsafe { instruction(memory.base as u64 + offset as u64, value) };
    panic!("native fault reference unexpectedly succeeded");
}

fn native_reference(kind: usize, offset: usize, value: u64, index: usize) -> [u64; 4] {
    let executable = std::env::current_exe().unwrap();
    let path = executable
        .parent()
        .unwrap()
        .join(format!("native-memory-{}-{index}", std::process::id()));
    let output = std::process::Command::new(executable)
        .args([
            "--exact",
            "runtime::tests::memory::faults::native_fault_child",
            "--test-threads=1",
        ])
        .env("SHIM_MEMORY_FAULT_KIND", kind.to_string())
        .env("SHIM_MEMORY_FAULT_ADDRESS", offset.to_string())
        .env("SHIM_MEMORY_FAULT_VALUE", value.to_string())
        .env("SHIM_MEMORY_FAULT_FILE", &path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?} {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(bytes.len(), 32);
    core::array::from_fn(|i| u64::from_ne_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap()))
}

#[test]
fn negative_index_register_literal_and_cross_page_faults_match_native() {
    let mut harness = Harness::new("fault-families");
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    // word、base register/value、index value、effective address、native kind。
    let cases = [
        (0xf85e_0c30u32, 1, page * 2 + 16, 0, page * 2 - 16, 0),
        (0xf81e_0c30, 1, page * 2 + 16, 0, page * 2 - 16, 1),
        (0xf862_7820, 1, page - 8, 1, page, 0),
        (0xf822_7820, 1, page - 8, 1, page, 1),
        (0xb8a2_d830, 1, page - 4, 1, page, 2),
        (
            0x5800_0010 | ((((page as u64 - PC) / 4) as u32) << 5),
            1,
            0,
            0,
            page,
            0,
        ),
        (
            0x9800_0010 | ((((page as u64 - PC) / 4) as u32) << 5),
            1,
            0,
            0,
            page,
            2,
        ),
        (0xf85f_c030, 1, page, 0, page - 4, 0),
        (0xf81f_c030, 1, page, 0, page - 4, 1),
        (0xb89f_e030, 1, page, 0, page - 2, 2),
        (0xf85e_0ff0, 31, page * 2 + 16, 0, page * 2 - 16, 0),
        (0xf81e_0ff0, 31, page * 2 + 16, 0, page * 2 - 16, 1),
    ];
    for (index, (word, rn, base, rm, address, kind)) in cases.into_iter().enumerate() {
        let memory = Memory::new();
        let mut frame = initial();
        set_base(&mut frame, rn, base as u64);
        frame.gpr[2] = rm;
        let mut expected = frame.clone();
        expected.pc = PC;
        let data_register = (word & 31) as usize;
        let value = if data_register == 31 {
            0
        } else {
            frame.gpr[data_register]
        };
        let native = native_reference(kind, address, value, index);
        let code = harness.publish(word, harness.artifact(word));
        let Stop::Fault(fault) =
            unsafe { harness.thread.run(&code, &mut frame, memory.base as u64) }.unwrap()
        else {
            panic!("{word:08x}: expected data abort")
        };
        assert_eq!(
            [
                fault.signal() as u64,
                fault.code() as u64,
                fault.address(),
                memory.prefix()
            ],
            native,
            "source {word:08x}, address {address:#x}"
        );
        architectural_eq(&frame, &expected);
    }
}
