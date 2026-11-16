//! 与独立原生故障对照，核对异常现场和跨页写入的可见副作用。

use super::*;

mod native;
use native::Access;

const INITIAL_BYTE: u8 = 0x87;
const PREFIX_SIZE: usize = 4;

struct Memory {
    base: *mut u8,
    page: usize,
}

impl Memory {
    fn new() -> Self {
        // SAFETY: sysconf has no pointer or memory preconditions.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        // SAFETY: The anonymous mapping has no pre-existing aliases.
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
        // SAFETY: This fixture owns all three pages and they are writable.
        unsafe { std::ptr::write_bytes(base, INITIAL_BYTE, page * 3) };
        // SAFETY: The middle page is aligned and entirely in the owned mapping.
        assert_eq!(
            unsafe { libc::mprotect(base.add(page).cast(), page, libc::PROT_NONE) },
            0
        );
        Self { base, page }
    }
    fn prefix(&self) -> [u8; PREFIX_SIZE] {
        // SAFETY: The prefix is the last four bytes of the readable first page.
        unsafe {
            self.base
                .add(self.page - PREFIX_SIZE)
                .cast::<[u8; PREFIX_SIZE]>()
                .read()
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: Memory owns this exact mapping and all accesses have ended.
        assert_eq!(unsafe { libc::munmap(self.base.cast(), self.page * 3) }, 0);
    }
}

#[derive(Debug)]
struct Case {
    word: u32,
    base_register: u32,
    base: usize,
    index: u64,
    address: usize,
    access: Access,
}

impl Case {
    fn check_prefix(&self, page: usize, store_value: u64, prefix: [u8; PREFIX_SIZE], origin: &str) {
        let data = store_value.to_le_bytes();
        // A non-atomic store can fault on the second page after some writable bytes commit.
        for (address, actual) in (page - PREFIX_SIZE..page).zip(prefix) {
            let written = if matches!(self.access, Access::Store) {
                address
                    .checked_sub(self.address)
                    .and_then(|index| data.get(index))
            } else {
                None
            };
            assert!(
                actual == INITIAL_BYTE || written == Some(&actual),
                "{origin} byte {address:#x}: got {actual:#x}, before {INITIAL_BYTE:#x}, store {written:#x?}; {self:#x?}"
            );
        }
    }
}

fn cases(page: usize) -> [Case; 12] {
    use Access::{Load, LoadSigned, Store};
    let literal = (((page as u64 - PC) / 4) as u32) << 5;
    [
        (0xf85e_0c30, 1, page * 2 + 16, 0, page * 2 - 16, Load),
        (0xf81e_0c30, 1, page * 2 + 16, 0, page * 2 - 16, Store),
        (0xf862_7820, 1, page - 8, 1, page, Load),
        (0xf822_7820, 1, page - 8, 1, page, Store),
        (0xb8a2_d830, 1, page - 4, 1, page, LoadSigned),
        (0x5800_0010 | literal, 1, 0, 0, page, Load),
        (0x9800_0010 | literal, 1, 0, 0, page, LoadSigned),
        (0xf85f_c030, 1, page, 0, page - 4, Load),
        (0xf81f_c030, 1, page, 0, page - 4, Store),
        (0xb89f_e030, 1, page, 0, page - 2, LoadSigned),
        (0xf85e_0ff0, 31, page * 2 + 16, 0, page * 2 - 16, Load),
        (0xf81e_0ff0, 31, page * 2 + 16, 0, page * 2 - 16, Store),
    ]
    .map(|(word, base_register, base, index, address, access)| Case {
        word,
        base_register,
        base,
        index,
        address,
        access,
    })
}

#[test]
fn negative_index_register_literal_and_cross_page_faults_match_native() {
    let mut harness = Harness::new("fault-families");
    // SAFETY: sysconf has no pointer or memory preconditions.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    for (index, case) in cases(page).into_iter().enumerate() {
        let memory = Memory::new();
        let mut frame = initial();
        set_base(&mut frame, case.base_register, case.base as u64);
        frame.gpr[2] = case.index;
        let mut expected = frame.clone();
        expected.pc = PC;
        let data_register = (case.word & 31) as usize;
        let value = if data_register == 31 {
            0
        } else {
            frame.gpr[data_register]
        };
        let native = case.access.observe_fault(case.address, value, index);
        let code = harness.publish(case.word, harness.artifact(case.word));
        // SAFETY: The fixture owns the guest window and the protected middle page.
        let Stop::Fault(fault) =
            unsafe { harness.thread.run(&code, &mut frame, memory.base as u64) }.unwrap()
        else {
            panic!("expected data abort: {case:#x?}")
        };
        assert_eq!(
            (fault.signal(), fault.code(), fault.address()),
            (native.signal, native.code, native.address),
            "{case:#x?}"
        );
        case.check_prefix(page, value, native.prefix, "native");
        case.check_prefix(page, value, memory.prefix(), "shim");
        architectural_eq(&frame, &expected);
    }
}
