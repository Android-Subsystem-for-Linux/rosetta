//! x64 主程序的独立 program break；A64 运行库继续使用自己的 brk。
use super::syscall::{MAX_X64_USER_ADDRESS, call};
use std::sync::Mutex;

struct ProgramBreak {
    start: u64,
    current: u64,
}

static PROGRAM_BREAK: Mutex<Option<ProgramBreak>> = Mutex::new(None);

pub(super) fn initialize(start: u64) {
    *PROGRAM_BREAK.lock().expect("x64 program break poisoned") = Some(ProgramBreak {
        start,
        current: start,
    });
}

pub(super) fn change(request: u64) -> u64 {
    let mut state = PROGRAM_BREAK.lock().expect("x64 program break poisoned");
    let state = state
        .as_mut()
        .expect("x64 program break is not initialized");
    let current = state.current;
    if request < state.start || request > MAX_X64_USER_ADDRESS {
        return current;
    }
    let Some(old_page) = page_end(current) else {
        return current;
    };
    let Some(new_page) = page_end(request) else {
        return current;
    };
    if new_page > old_page {
        let mapped = call(
            libc::SYS_mmap,
            [
                old_page,
                new_page - old_page,
                (libc::PROT_READ | libc::PROT_WRITE) as u64,
                (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE) as u64,
                -1_i64 as u64,
                0,
            ],
        );
        match mapped {
            Ok(address) if address == old_page => {}
            Ok(address) => {
                eprintln!(
                    "x64rt: brk mapping changed address: requested={old_page:#x} actual={address:#x}"
                );
                if let Err(error) =
                    call(libc::SYS_munmap, [address, new_page - old_page, 0, 0, 0, 0])
                {
                    eprintln!(
                        "x64rt: cleanup misplaced brk mapping at {address:#x} failed: {error}"
                    );
                }
                return current;
            }
            Err(_) => return current,
        }
    } else if new_page < old_page
        && call(
            libc::SYS_munmap,
            [new_page, old_page - new_page, 0, 0, 0, 0],
        )
        .is_err()
    {
        return current;
    }
    state.current = request;
    request
}

fn page_end(address: u64) -> Option<u64> {
    address.checked_add(4095).map(|value| value & !4095)
}
