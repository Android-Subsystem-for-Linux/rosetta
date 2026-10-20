//! 每个可达发射指令前插入真实 BRK，从内核 ucontext 恢复架构状态。
//! 每次捕获在独立子进程，不能把测试信号处置装进产品或其他测试线程。
use super::*;
use crate::{
    backend::Compiler,
    recovery::NativeState,
    source::{Isa, Source},
};
use std::{
    fs::OpenOptions,
    os::fd::AsRawFd,
    sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, Ordering},
};

static ARTIFACT: AtomicPtr<Artifact> = AtomicPtr::new(std::ptr::null_mut());
static FRAME: AtomicPtr<Frame> = AtomicPtr::new(std::ptr::null_mut());
static CODE: AtomicU64 = AtomicU64::new(0);
static OUTPUT: AtomicI32 = AtomicI32::new(-1);
const BASE: u64 = 0x1234_5678_9000;
const MAGIC: u64 = 0x5348_494d_4650_5431;
const LOADED: u64 = 0xa5f0_abcd_9876_3210;
const CHANGED: u64 = 0xfedc_ba98_7654_32ef;

fn initial(isa: Isa) -> Frame {
    let mut frame = Frame::new(isa);
    frame.gpr = core::array::from_fn(|i| 0x0123_4567_0000_0000 | (i as u64 * 0x0101_0101));
    frame.sp = 0x1234_abf0;
    frame.flags = if isa == Isa::A64 { 0x9000_0000 } else { 0x202 };
    frame.tls = [0x1111, 0x2222, 0x3333, 0x4444];
    frame.q = core::array::from_fn(|i| core::array::from_fn(|j| (i * 9 + j * 11) as u8));
    frame.fpcr = 0x0040_0000;
    frame.fpsr = 0x0800_0000;
    frame
}

fn source(case: usize) -> Source {
    let (isa, bytes) = match case {
        0 => (
            Isa::A64,
            [0xaa01_03e0u32, 0xb13f_fe30, 0xd100_43ff, 0xd400_0001]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        ),
        1 => (
            Isa::X64,
            vec![
                0x48, 0x01, 0xd8, 0x48, 0x31, 0xc9, 0x48, 0x81, 0xea, 0xfe, 0xff, 0xff, 0xff, 0x0f,
                0x05,
            ],
        ),
        2 => (Isa::A64, 0xd63f_03c0u32.to_le_bytes().to_vec()),
        3 => (Isa::A64, 0xf940_0020u32.to_le_bytes().to_vec()),
        4 => (Isa::A64, 0x9b1b_7230u32.to_le_bytes().to_vec()),
        5 => (Isa::A64, 0x8b30_63ffu32.to_le_bytes().to_vec()),
        6 => (Isa::A64, 0xb379_3232u32.to_le_bytes().to_vec()),
        7 => (Isa::A64, 0xfa51_0209u32.to_le_bytes().to_vec()),
        8 => (Isa::A64, 0x9e66_0212u32.to_le_bytes().to_vec()),
        9 => (Isa::A64, 0x9e67_0250u32.to_le_bytes().to_vec()),
        10 => (Isa::A64, 0x4e08_0f9fu32.to_le_bytes().to_vec()),
        11 => (Isa::A64, 0x4e18_1f7fu32.to_le_bytes().to_vec()),
        12 => (Isa::A64, 0x4e1c_2ff2u32.to_le_bytes().to_vec()),
        13 => (Isa::A64, 0xf2c2_469cu32.to_le_bytes().to_vec()),
        14 => (
            Isa::X64,
            vec![
                0x01, 0xd8, 0x31, 0xc9, 0x81, 0xea, 0xfe, 0xff, 0xff, 0xff, 0x0f, 0x05,
            ],
        ),
        15 => (
            Isa::A64,
            [0xaa01_03e0u32, 0x313f_fe30, 0x5100_43ff, 0xd400_0001]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect(),
        ),
        16 => (Isa::A64, 0xfa51_0a09u32.to_le_bytes().to_vec()),
        17 => (Isa::X64, vec![0x66, 0x48, 0x0f, 0x05]),
        18 => (Isa::A64, 0xf940_0030u32.to_le_bytes().to_vec()),
        19 => (Isa::A64, 0x3940_0032u32.to_le_bytes().to_vec()),
        20 => (Isa::X64, vec![0x8a, 0x03]),
        21 => (Isa::X64, vec![0x66, 0x8b, 0x03]),
        22 => (Isa::X64, vec![0x8b, 0x03]),
        23 => (Isa::A64, 0xb940_0030u32.to_le_bytes().to_vec()),
        24 => (Isa::A64, 0xf940_0252u32.to_le_bytes().to_vec()),
        25 => {
            let mut bytes = vec![0x48, 0xb8];
            bytes.extend_from_slice(&CHANGED.to_le_bytes());
            bytes.extend_from_slice(&[0x8a, 0x03]);
            (Isa::X64, bytes)
        }
        26 => (Isa::A64, 0x7940_003bu32.to_le_bytes().to_vec()),
        27 => (Isa::A64, 0xf940_03f0u32.to_le_bytes().to_vec()),
        _ => panic!("case"),
    };
    Source::new(isa, BASE, bytes).unwrap()
}

unsafe extern "C" fn capture(signo: i32, _info: *mut libc::siginfo_t, raw: *mut libc::c_void) {
    let Some(artifact) = (unsafe { ARTIFACT.load(Ordering::Relaxed).as_ref() }) else {
        unsafe {
            libc::_exit(90);
        }
    };
    let Some(saved) = (unsafe { FRAME.load(Ordering::Relaxed).as_ref() }) else {
        unsafe {
            libc::_exit(91);
        }
    };
    let context = unsafe { &mut *raw.cast::<libc::ucontext_t>() };
    let Ok(native) = context::SignalContext::new(context).capture() else {
        unsafe {
            libc::_exit(92);
        }
    };
    let Some(offset) = native
        .pc
        .checked_sub(CODE.load(Ordering::Relaxed))
        .and_then(|n| u32::try_from(n).ok())
    else {
        unsafe {
            libc::_exit(93);
        }
    };
    let Ok(recovered) = artifact.recover(offset, &native, saved) else {
        unsafe {
            libc::_exit(94);
        }
    };
    let mut packet = [0u64; 207];
    packet[0] = MAGIC;
    packet[1] = signo as u64;
    packet[2] = u64::from(offset);
    packet[3..107].copy_from_slice(&frame_words(&recovered));
    packet[107..].copy_from_slice(&native_words(&native));
    let result = unsafe {
        libc::write(
            OUTPUT.load(Ordering::Relaxed),
            packet.as_ptr().cast(),
            core::mem::size_of_val(&packet),
        )
    };
    unsafe {
        libc::_exit(if result == core::mem::size_of_val(&packet) as isize {
            0
        } else {
            95
        });
    }
}

fn frame_words(frame: &Frame) -> [u64; 104] {
    let mut words = [0; 104];
    words[..31].copy_from_slice(&frame.gpr);
    words[31] = frame.sp;
    words[32] = frame.pc;
    words[33] = frame.flags;
    words[34..38].copy_from_slice(&frame.tls);
    for (i, q) in frame.q.iter().enumerate() {
        words[38 + i * 2] = u64::from_ne_bytes(q[..8].try_into().unwrap());
        words[39 + i * 2] = u64::from_ne_bytes(q[8..].try_into().unwrap());
    }
    words[102] = frame.fpcr;
    words[103] = frame.fpsr;
    words
}

fn native_words(state: &NativeState) -> [u64; 100] {
    let mut words = [0; 100];
    words[..31].copy_from_slice(&state.gpr);
    words[31] = state.sp;
    words[32] = state.pc;
    words[33] = state.flags;
    for (i, q) in state.q.iter().enumerate() {
        words[34 + i * 2] = u64::from_ne_bytes(q[..8].try_into().unwrap());
        words[35 + i * 2] = u64::from_ne_bytes(q[8..].try_into().unwrap());
    }
    words[98] = state.fpcr;
    words[99] = state.fpsr;
    words
}

fn native_alu(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let result: u64;
    let flags: u64;
    unsafe {
        match kind {
            0 => {
                core::arch::asm!("adds {result}, {left}, {right}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            1 => {
                core::arch::asm!("subs {result}, {left}, {right}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            _ => {
                core::arch::asm!("eor {result}, {left}, {right}","tst {result}, {result}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
        }
    }
    (result, flags)
}

fn rflags(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let (result, nzcv) = native_alu(left, right, kind);
    let carry = if kind == 1 {
        u64::from(nzcv & (1 << 29) == 0)
    } else {
        (nzcv >> 29) & 1
    };
    let auxiliary = match kind {
        0 => u64::from((left & 15) + (right & 15) > 15),
        1 => u64::from((left & 15) < (right & 15)),
        _ => 0,
    };
    let flags = 0x202
        | carry
        | ((u64::from((result as u8).count_ones().is_multiple_of(2))) << 2)
        | (auxiliary << 4)
        | (((nzcv >> 30) & 1) << 6)
        | (((nzcv >> 31) & 1) << 7)
        | (((nzcv >> 28) & 1) << 11);
    (result, flags)
}

fn native_alu32(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let result: u64;
    let flags: u64;
    unsafe {
        match kind {
            0 => {
                core::arch::asm!("adds {result:w}, {left:w}, {right:w}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            1 => {
                core::arch::asm!("subs {result:w}, {left:w}, {right:w}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
            _ => {
                core::arch::asm!("eor {result:w}, {left:w}, {right:w}","tst {result:w}, {result:w}","mrs {flags}, nzcv",left=in(reg)left,right=in(reg)right,result=out(reg)result,flags=out(reg)flags,options(nomem,nostack))
            }
        }
    }
    (result, flags)
}

fn rflags32(left: u64, right: u64, kind: u8) -> (u64, u64) {
    let (result, flags) = native_alu32(left, right, kind);
    let (_, auxiliary) = rflags(u64::from(left as u32), u64::from(right as u32), kind);
    let carry = if kind == 1 {
        u64::from(flags & (1 << 29) == 0)
    } else {
        (flags >> 29) & 1
    };
    let status = 0x202
        | carry
        | (auxiliary & 0x14)
        | (((flags >> 30) & 1) << 6)
        | (((flags >> 31) & 1) << 7)
        | (((flags >> 28) & 1) << 11);
    (result, status)
}

fn expected(case: usize, pc: u64) -> Frame {
    let isa = source(case).isa();
    let mut frame = initial(isa);
    frame.pc = pc;
    if case == 15 {
        frame.sp = 0x0102_0304_1234_abf0;
    }
    if case == 16 {
        frame.flags = 0x4000_0000;
    }
    if case >= 18 {
        if isa == Isa::A64 {
            frame.gpr[if case == 24 { 18 } else { 1 }] = 8;
        } else {
            frame.gpr[3] = 8;
        }
    }
    if case == 27 {
        frame.sp = 8;
    }
    match case {
        0 => {
            if pc >= BASE + 4 {
                frame.gpr[0] = frame.gpr[1];
            }
            if pc >= BASE + 8 {
                let (value, flags) = native_alu(frame.gpr[17], 4095, 0);
                frame.gpr[16] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 12 {
                frame.sp -= 16;
            }
        }
        1 => {
            if pc >= BASE + 3 {
                let (value, flags) = rflags(frame.gpr[0], frame.gpr[3], 0);
                frame.gpr[0] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 6 {
                let (value, flags) = rflags(frame.gpr[1], frame.gpr[1], 2);
                frame.gpr[1] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 13 {
                let (value, flags) = rflags(frame.gpr[2], u64::MAX - 1, 1);
                frame.gpr[2] = value;
                frame.flags = flags;
            }
        }
        2 => {
            if pc != BASE {
                assert_eq!(pc, frame.gpr[30]);
                frame.gpr[30] = BASE + 4;
            }
        }
        3 => {
            frame.gpr[1] = 0;
        }
        4 => {
            if pc > BASE {
                frame.gpr[16] = frame.gpr[17]
                    .wrapping_mul(frame.gpr[27])
                    .wrapping_add(frame.gpr[28]);
            }
        }
        5 => {
            if pc > BASE {
                frame.sp = frame.sp.wrapping_add(frame.gpr[16]);
            }
        }
        6 => {
            if pc > BASE {
                let mask = 0x1fffu64 << 7;
                frame.gpr[18] = (frame.gpr[18] & !mask) | ((frame.gpr[17] << 7) & mask);
            }
        }
        7 => {
            if pc > BASE {
                frame.flags = 0x9000_0000;
            }
        }
        8 => {
            if pc > BASE {
                frame.gpr[18] = u64::from_le_bytes(frame.q[16][..8].try_into().unwrap());
            }
        }
        9 => {
            if pc > BASE {
                frame.q[16][..8].copy_from_slice(&frame.gpr[18].to_le_bytes());
                frame.q[16][8..].fill(0);
            }
        }
        10 => {
            if pc > BASE {
                frame.q[31][..8].copy_from_slice(&frame.gpr[28].to_le_bytes());
                frame.q[31][8..].copy_from_slice(&frame.gpr[28].to_le_bytes());
            }
        }
        11 => {
            if pc > BASE {
                frame.q[31][8..].copy_from_slice(&frame.gpr[27].to_le_bytes());
            }
        }
        12 => {
            if pc > BASE {
                frame.gpr[18] = i32::from_le_bytes(frame.q[31][12..].try_into().unwrap()) as u64;
            }
        }
        13 => {
            if pc > BASE {
                frame.gpr[28] = (frame.gpr[28] & !(0xffffu64 << 32)) | (0x1234u64 << 32);
            }
        }
        14 => {
            if pc >= BASE + 2 {
                let (value, flags) = rflags32(frame.gpr[0], frame.gpr[3], 0);
                frame.gpr[0] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 4 {
                let (value, flags) = rflags32(frame.gpr[1], frame.gpr[1], 2);
                frame.gpr[1] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 10 {
                let (value, flags) = rflags32(frame.gpr[2], u64::MAX - 1, 1);
                frame.gpr[2] = value;
                frame.flags = flags;
            }
        }
        15 => {
            if pc >= BASE + 4 {
                frame.gpr[0] = frame.gpr[1];
            }
            if pc >= BASE + 8 {
                let (value, flags) = native_alu32(frame.gpr[17], 4095, 0);
                frame.gpr[16] = value;
                frame.flags = flags;
            }
            if pc >= BASE + 12 {
                frame.sp = u64::from((frame.sp as u32).wrapping_sub(16));
            }
        }
        16 => {
            if pc > BASE {
                frame.flags = native_alu(frame.gpr[16], 17, 1).1;
            }
        }
        17 => {}
        18 | 19 | 23 | 24 | 26 => {
            if pc > BASE {
                let (index, value) = match case {
                    18 => (16, LOADED),
                    19 => (18, u64::from(LOADED as u8)),
                    23 => (16, u64::from(LOADED as u32)),
                    24 => (18, LOADED),
                    26 => (27, u64::from(LOADED as u16)),
                    _ => unreachable!(),
                };
                frame.gpr[index] = value;
            }
        }
        20..=22 => {
            if pc > BASE {
                frame.gpr[0] = match case {
                    20 => (frame.gpr[0] & !255) | (LOADED & 255),
                    21 => (frame.gpr[0] & !65535) | (LOADED & 65535),
                    22 => u64::from(LOADED as u32),
                    _ => unreachable!(),
                };
            }
        }
        25 => {
            if pc >= BASE + 10 {
                frame.gpr[0] = CHANGED;
            }
            if pc >= BASE + 12 {
                frame.gpr[0] = (frame.gpr[0] & !255) | (LOADED & 255);
            }
        }
        27 => {}
        _ => unreachable!(),
    }
    frame
}

#[test]
fn capture_child() {
    let Ok(case) = std::env::var("SHIM_RECOVERY_CASE") else {
        return;
    };
    let case: usize = case.parse().unwrap();
    let offset: isize = std::env::var("SHIM_RECOVERY_OFFSET")
        .unwrap()
        .parse()
        .unwrap();
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("SHIM_RECOVERY_FILE").unwrap())
        .unwrap();
    let artifact = Compiler::compile(source(case)).unwrap();
    let artifact = Arc::new(if offset >= 0 {
        artifact.with_trap(offset as usize)
    } else {
        artifact
    });
    let executable = Arena::new(65536)
        .unwrap()
        .publish(Arc::clone(&artifact))
        .unwrap();
    let mut state = initial(artifact.source().isa());
    let mut memory = [0u8; 64];
    if case >= 18 {
        memory[8..16].copy_from_slice(&LOADED.to_le_bytes());
        state.window_base = memory.as_mut_ptr() as u64;
        if state.isa() == Isa::A64 {
            state.gpr[if case == 24 { 18 } else { 1 }] = 8;
        } else {
            state.gpr[3] = 8;
        }
    }
    if case == 27 {
        state.sp = 8;
    }
    if case == 15 {
        state.sp = 0x0102_0304_1234_abf0;
    }
    if case == 16 {
        state.flags = 0x4000_0000;
    }
    if case == 3 {
        state.gpr[1] = 0;
    }
    ARTIFACT.store(Arc::as_ptr(&artifact).cast_mut(), Ordering::Relaxed);
    let state_pointer = std::ptr::addr_of_mut!(state);
    FRAME.store(state_pointer, Ordering::Relaxed);
    CODE.store(
        executable.mapping.execute.as_ptr() as u64 + executable.offset as u64,
        Ordering::Relaxed,
    );
    OUTPUT.store(output.as_raw_fd(), Ordering::Relaxed);
    for signal in [libc::SIGTRAP, libc::SIGSEGV, libc::SIGBUS, libc::SIGILL] {
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        action.sa_sigaction = capture as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        unsafe {
            libc::sigfillset(&mut action.sa_mask);
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
    unsafe {
        asm::enter(
            state_pointer,
            executable.mapping.execute.as_ptr() as u64 + executable.offset as u64,
        );
    }
    std::process::exit(3); // 此处表示注入点不可达，不算捕获通过。
}

#[test]
fn every_reachable_native_instruction_recovers_full_supported_state() {
    let binary = std::env::current_exe().unwrap();
    let directory = binary.parent().unwrap();
    let mut captured = 0;
    let mut unreachable = 0;
    for case in (0..28).filter(|case| *case != 3) {
        let artifact = Compiler::compile(source(case)).unwrap();
        for offset in (0..artifact.code().len()).step_by(4) {
            let path = directory.join(format!("recovery-{}-{case}-{offset}", std::process::id()));
            let result = run_child(&binary, case, offset as isize, &path);
            if result == 3 {
                unreachable += 1;
                continue;
            }
            assert_eq!(result, 0, "case {case} native offset {offset}");
            let bytes = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let words: Vec<_> = bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|bytes| u64::from_ne_bytes(*bytes))
                .collect();
            assert_eq!(words.len(), 207);
            assert_eq!(words[0], MAGIC);
            assert_eq!(words[1], libc::SIGTRAP as u64);
            assert_eq!(words[2], offset as u64);
            if (18..=26).contains(&case) {
                let memory = artifact
                    .state_points()
                    .iter()
                    .find(|point| point.memory)
                    .unwrap();
                if offset as u32 >= memory.end {
                    // 独立于恢复器返回的 PC 判断提交边界，不能让旧 PC 和
                    // 旧结果同时错误时仍被“按返回 PC 选预期值”掩盖。
                    assert_eq!(
                        words[35],
                        source(case).end(),
                        "load committed: case {case} offset {offset}"
                    );
                }
            }
            if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
                let directory = std::path::Path::new(&directory);
                std::fs::create_dir_all(directory).unwrap();
                let stem = format!("recovery-{case}-{offset:04}");
                std::fs::write(directory.join(format!("{stem}.capture")), &bytes).unwrap();
                std::fs::write(
                    directory.join(format!("{stem}.code")),
                    artifact.with_trap(offset).code(),
                )
                .unwrap();
                std::fs::write(
                    directory.join(format!("{stem}.points")),
                    format!("{:#?}", artifact.state_points()),
                )
                .unwrap();
            }
            let expected = frame_words(&expected(case, words[35]));
            for index in 0..104 {
                if source(case).isa() == Isa::X64 && (16..31).contains(&index) {
                    continue;
                }
                assert_eq!(
                    words[3 + index],
                    expected[index],
                    "case {case} native offset {offset} state word {index}, pc={:#x}",
                    words[35]
                );
            }
            captured += 1;
        }
    }
    assert!(captured > 40);
    println!(
        "precise recovery: captured={captured} unreachable={unreachable}; all supported architectural words compared"
    );
}

#[test]
fn actual_guest_load_fault_recovers_all_gprs_vectors_and_flags() {
    let binary = std::env::current_exe().unwrap();
    let path = binary
        .parent()
        .unwrap()
        .join(format!("recovery-{}-fault", std::process::id()));
    assert_eq!(run_child(&binary, 3, -1, &path), 0);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let words: Vec<_> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_ne_bytes(*bytes))
        .collect();
    assert_eq!(words.len(), 207);
    assert_eq!(words[0], MAGIC);
    assert_eq!(words[1], libc::SIGSEGV as u64);
    assert_eq!(&words[3..107], &frame_words(&expected(3, BASE)));
}

fn run_child(binary: &std::path::Path, case: usize, offset: isize, path: &std::path::Path) -> i32 {
    let output = std::process::Command::new(binary)
        .args([
            "--exact",
            "runtime::recovery_tests::capture_child",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("SHIM_RECOVERY_CASE", case.to_string())
        .env("SHIM_RECOVERY_OFFSET", offset.to_string())
        .env("SHIM_RECOVERY_FILE", path)
        .output()
        .unwrap();
    if output.status.code() == Some(3) {
        std::fs::remove_file(path).unwrap();
    }
    if !matches!(output.status.code(), Some(0 | 3)) {
        panic!(
            "child {:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    output.status.code().unwrap()
}
