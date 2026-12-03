//! A64 直线段 X16 映射基址复用：发射计数、改写/分支目标失效、以及复用访存的精确故障恢复。

use super::*;
use crate::frontend::Block;

const ADD_X16_X27_X19: u32 = 0x8b13_0370; // add x16, x27, x19

fn words(code: &[u8]) -> Vec<u32> {
    code.as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(u32::from_le_bytes)
        .collect()
}

fn compile_a64(instructions: &[u32]) -> Artifact {
    let bytes: Vec<u8> = instructions
        .iter()
        .copied()
        .flat_map(u32::to_le_bytes)
        .collect();
    let target = target();
    let crate::frontend::Scan::Complete(block) = Block::scan(
        PC,
        Source::new(Isa::A64, PC, bytes).unwrap(),
        target.guest_a64(),
    )
    .unwrap() else {
        panic!("straight-line or self-contained A64 test block");
    };
    Compiler::compile_block(block, target).unwrap()
}

#[test]
fn a64_straight_line_memory_reuses_x16_and_invalidates_on_clobber_or_label() {
    // 1. 连续标量/成对/SIMD、无副作用 ALU 与栈访问共用同一次窗口基址加法。
    let run = compile_a64(&[
        0xf940_0660, // ldr x0, [x19, #8]
        0x9100_0400, // add x0, x0, #1
        0xf900_0be0, // str x0, [sp, #16] (SP 访存不触碰 x16)
        0xf900_0a60, // str x0, [x19, #16]
        0xa940_0a61, // ldp x1, x2, [x19, #0]
        0xfd40_0e60, // ldr d0, [x19, #24]
        0xfd00_1260, // str d0, [x19, #32]
    ]);
    assert_eq!(
        words(run.code())
            .into_iter()
            .filter(|&w| w == ADD_X16_X27_X19)
            .count(),
        1
    );

    // 2. 基址被 load 或 ALU 改写后，后续访存必须重新建立 x16。
    let clobbered = compile_a64(&[
        0xf940_0660, // ldr x0, [x19, #8]
        0xf940_0a73, // ldr x19, [x19, #16] (复用旧 x16，但改写 x19)
        0xf940_0661, // ldr x1, [x19, #8] (必须重算 x16)
        0x9100_2273, // add x19, x19, #8 (改写 x19)
        0xf940_0662, // ldr x2, [x19, #8] (必须重算 x16)
    ]);
    assert_eq!(
        words(clobbered.code())
            .into_iter()
            .filter(|&w| w == ADD_X16_X27_X19)
            .count(),
        3
    );

    // 3. 第二条访存成为独立分支目标时不得复用前驱的 x16。
    let branched = compile_a64(&[
        0xb400_0042, // cbz x2, +8 (跳到第二条 ldr)
        0xf940_0660, // ldr x0, [x19, #8]
        0xf940_0a61, // ldr x1, [x19, #16] (分支目标，必须重算 x16)
    ]);
    assert_eq!(
        words(branched.code())
            .into_iter()
            .filter(|&w| w == ADD_X16_X27_X19)
            .count(),
        2
    );
}

#[test]
fn reused_x16_access_executes_and_recovers_exact_fault_and_base_rewrite() {
    // SAFETY: sysconf 无内存前提。
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    // 两页：第一页 RW，第二页先 PROT_NONE 触发精确 Data Abort，随后改 RW 续跑。
    // SAFETY: 新建匿名私有映射，由本测试独占并在末尾 munmap。
    let base = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page * 2,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(base, libc::MAP_FAILED);
    let bytes = base.cast::<u8>();
    let first_value = 0x1122_3344_5566_7788u64;
    let second_value = 0x8877_6655_4433_2211u64;
    // SAFETY: 两页刚映射为 RW 且对齐，随后只将第二页设为 PROT_NONE。
    unsafe {
        bytes.add(page - 8).cast::<u64>().write(first_value);
        bytes.add(page).cast::<u64>().write(second_value);
        assert_eq!(
            libc::mprotect(bytes.add(page).cast(), page, libc::PROT_NONE),
            0
        );
    }

    // x19 = page - 16：[x19, #8] 落第一页末尾，[x19, #16] 落第二页首字（故障）。
    let instructions = [
        0xf940_0660u32, // ldr x0, [x19, #8]
        0x9100_0400,    // add x0, x0, #1
        0xf940_0a73,    // ldr x19, [x19, #16] (复用 x16，且目的等于基址)
    ];
    let artifact = compile_a64(&instructions);
    assert_eq!(
        words(artifact.code())
            .into_iter()
            .filter(|&w| w == ADD_X16_X27_X19)
            .count(),
        1
    );
    let mut arena = Arena::new(4096).unwrap();
    let executable = arena.publish(&artifact).unwrap();
    let mut thread = ExecutionThread::new().unwrap();
    let mut frame = initial();
    let guest_base = (page - 16) as u64;
    frame.pc = PC;
    frame.gpr[19] = guest_base;

    // SAFETY: 产物、Frame 与两页窗口在本次调用期间存活。
    let stop = unsafe { thread.run(&executable, &mut frame, base as u64) }.unwrap();
    let Stop::Fault(fault) = stop else {
        panic!("expected data abort on reused load, got {stop:?}");
    };
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(fault.address(), page as u64);
    assert_eq!(frame.pc, PC + 8);
    assert_eq!(frame.gpr[0], first_value + 1);
    assert_eq!(frame.gpr[19], guest_base);

    // 放开第二页权限，从故障 PC 单独续跑（入口无缓存，重新建立 x16）。
    // SAFETY: 第二页在本测试独占的映射内，尚无并发访问。
    unsafe {
        assert_eq!(
            libc::mprotect(
                bytes.add(page).cast(),
                page,
                libc::PROT_READ | libc::PROT_WRITE
            ),
            0
        );
    }
    let resume = Compiler::compile(
        Source::new(Isa::A64, PC + 8, instructions[2].to_le_bytes().as_slice()).unwrap(),
        target(),
    )
    .unwrap();
    let resume = arena.publish(&resume).unwrap();
    // SAFETY: 产物、Frame 与两页窗口在本次调用期间存活。
    let stop = unsafe { thread.run(&resume, &mut frame, base as u64) }.unwrap();
    assert_eq!(stop, Stop::Boundary(ExitKind::Fallthrough));
    assert_eq!(frame.pc, PC + 12);
    assert_eq!(frame.gpr[19], second_value);

    // SAFETY: 所有执行已结束，释放本测试独占映射。
    unsafe {
        assert_eq!(libc::munmap(base, page * 2), 0);
    }
}
