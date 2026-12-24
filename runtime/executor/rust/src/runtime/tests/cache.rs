//! Cache/barrier 的原生对照、地址虚拟化及精确恢复；数据窗真实按宿主页对齐。

mod barriers;
mod faults;
mod native;
mod operations;
mod recovery;
mod zero;

use super::*;
use crate::{ir::CacheOp, runtime::memory::Reservation};

const PC: u64 = 0x1000;
const CASES: [(u32, CacheOp); 5] = [
    (0xd50b_7b20, CacheOp::CleanToPou),
    (0xd50b_7a20, CacheOp::CleanToPoc),
    (0xd50b_7e20, CacheOp::CleanInvalidateToPoc),
    (0xd50b_7420, CacheOp::Zero),
    (0xd50b_7520, CacheOp::InvalidateInstruction),
];

fn window() -> Reservation {
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let mut window = Reservation::new(3 * page).unwrap();
    window
        .protect(0, 2 * page, libc::PROT_READ | libc::PROT_WRITE)
        .unwrap();
    window
}

fn initialize(window: &Reservation) {
    for offset in 0..2 * window.page_size() {
        unsafe {
            (window.base() as *mut u8)
                .add(offset)
                .write(0x80 | ((offset * 37) & 127) as u8)
        };
    }
}

fn contents(window: &Reservation) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts(window.base() as *const u8, 2 * window.page_size()) }
        .to_vec()
}

fn input() -> Frame {
    let mut state = frame(Isa::A64);
    state.pc = PC;
    state.flags = 0x9d63_b58a_95c3_6a91;
    state.fpcr = 0x0040_0000;
    state.fpsr = 0x0800_0000;
    state
}

fn completed(before: &Frame, window: &Reservation, kind: ExitKind, length: u64) -> Frame {
    let mut expected = before.clone();
    expected.pc = PC + length;
    expected.window_base = window.base();
    expected.exit = kind.encode(if kind == ExitKind::Fallthrough { 0 } else { 4 });
    expected
}
