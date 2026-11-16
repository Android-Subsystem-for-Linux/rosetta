//! 原生访存故障在独立子进程采样，保留宿主送达的信号和地址。

use super::{Memory, PREFIX_SIZE};
use crate::runtime::tests::child_test;
use std::{
    fs::OpenOptions,
    os::fd::AsRawFd,
    path::Path,
    sync::atomic::{AtomicI32, AtomicPtr, Ordering},
};

#[derive(Clone, Copy, Debug)]
pub(super) enum Access {
    Load,
    Store,
    LoadSigned,
}

pub(super) struct Observation {
    pub signal: i32,
    pub code: i32,
    pub address: u64,
    pub(super) prefix: [u8; PREFIX_SIZE],
}

static OUTPUT: AtomicI32 = AtomicI32::new(-1);
static MEMORY: AtomicPtr<Memory> = AtomicPtr::new(std::ptr::null_mut());

impl Access {
    const ALL: [Self; 3] = [Self::Load, Self::Store, Self::LoadSigned];

    pub fn observe_fault(self, offset: usize, value: u64, index: usize) -> Observation {
        let mut child = child_test(module_path!(), "native_fault_child");
        let path = Path::new(child.get_program())
            .parent()
            .unwrap()
            .join(format!("native-memory-{}-{index}", std::process::id()));
        let output = child
            .env("SHIM_MEMORY_FAULT_KIND", (self as usize).to_string())
            .env("SHIM_MEMORY_FAULT_ADDRESS", offset.to_string())
            .env("SHIM_MEMORY_FAULT_VALUE", value.to_string())
            .env("SHIM_MEMORY_FAULT_FILE", &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "native {self:?} at {offset:#x}: {:?}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(bytes.len(), size_of::<[u64; 4]>());
        let [signal, code, address, prefix] = std::array::from_fn(|i| {
            u64::from_ne_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
        });
        Observation {
            signal: signal as i32,
            code: code as i32,
            address,
            prefix: (prefix as u32).to_ne_bytes(),
        }
    }

    fn instruction(self) -> unsafe extern "C" fn(u64, u64) {
        match self {
            Self::Load => shim_test_native_fault_load,
            Self::Store => shim_test_native_fault_store,
            Self::LoadSigned => shim_test_native_fault_signed,
        }
    }
}

unsafe extern "C" fn capture(signal: i32, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
    // SAFETY: The isolated child publishes the live fixture before arming the handler.
    let memory = unsafe { &*MEMORY.load(Ordering::Relaxed) };
    // SAFETY: The kernel supplied initialized siginfo for a synchronous fault.
    let (code, address) = unsafe { ((*info).si_code, (*info).si_addr() as u64) };
    let packet = [
        signal as u64,
        code as u64,
        address.wrapping_sub(memory.base as u64),
        u64::from(u32::from_ne_bytes(memory.prefix())),
    ];
    let size = size_of_val(&packet);
    // SAFETY: OUTPUT is the live capture file and packet is readable for this write.
    let written =
        unsafe { libc::write(OUTPUT.load(Ordering::Relaxed), packet.as_ptr().cast(), size) };
    // SAFETY: Exiting the child ends access to the capture file and fault fixture.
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

unsafe extern "C" {
    fn shim_test_native_fault_load(address: u64, value: u64);
    fn shim_test_native_fault_store(address: u64, value: u64);
    fn shim_test_native_fault_signed(address: u64, value: u64);
}

#[test]
fn native_fault_child() {
    let Ok(kind) = std::env::var("SHIM_MEMORY_FAULT_KIND") else {
        return;
    };
    let access = Access::ALL[kind.parse::<usize>().unwrap()];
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
    let mut memory = Memory::new();
    assert!(
        offset <= memory.page * 3 - size_of::<u64>(),
        "native {access:?} offset {offset:#x} outside the fault fixture"
    );
    OUTPUT.store(output.as_raw_fd(), Ordering::Relaxed);
    MEMORY.store(&raw mut memory, Ordering::Relaxed);

    for signal in [libc::SIGSEGV, libc::SIGBUS] {
        // SAFETY: Zero is valid initial storage for libc's sigaction.
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = capture as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        // SAFETY: This is the isolated child and action remains live for both calls.
        unsafe {
            assert_eq!(libc::sigemptyset(&mut action.sa_mask), 0);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    // SAFETY: The requested operands are in the owned mapping, with capture armed.
    unsafe { (access.instruction())(memory.base as u64 + offset as u64, value) };
    eprintln!("native {access:?} at {offset:#x} unexpectedly succeeded");
    // SAFETY: Signal dispositions still refer to the fixture; exit before dropping it.
    unsafe { libc::_exit(92) };
}
