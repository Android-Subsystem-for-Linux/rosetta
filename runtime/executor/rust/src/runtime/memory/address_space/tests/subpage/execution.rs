//! 16 KiB 模拟端到端执行回归：A64 独占原子对、跨 4 KiB SIMD 结构、x64 跨页栈与回滚、
//! `AliasPool` 截断文件精确 `SIGBUS` 与 `Gate` 跨页视图。
use super::*;
use crate::{
    backend::Compiler,
    ir::ExitKind,
    runtime::{
        ExecutionThread, Stop,
        gate::Gate,
        signal::{NativeOutcome, SoftMmuTrapKind},
    },
    soft_mmu::SoftMmuMode,
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target, X64AddressWidth},
};
use asl_abi_shim::{
    ExecutionFloatingPoint, ExecutionRegisters, ExecutionSegments, ExecutionStateView,
};
use zerocopy::IntoBytes;

#[test]
fn a64_exclusive_and_simd_structure_cross_4k_on_m2() {
    let mut execution = ExecutionThread::new().unwrap();
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 32, 32);

    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    unsafe { space.map(Fixture::arguments(2 * PAGE, PAGE, RW, PRIVATE, 0)) }.unwrap();
    let va_p0 = translate(&space, PAGE);
    let va_p1 = translate(&space, 2 * PAGE);
    assert_ne!(va_p0 + PAGE, va_p1);

    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let window_base = space.window_base().unwrap();
    let window_size = space.capacity().unwrap();
    let page_table = space.page_table_base();
    let alias_pool = space.alias_pool_range();

    // 1. A64 独占原子序列 `LDXR X1, [X0]; ADD X1, X1, #7; STXR W2, X1, [X0]` 经 SingleStep 在 M2 页执行。
    unsafe { ((va_p0 + 64) as *mut u64).write_unaligned(41) };
    let excl_words: [u32; 3] = [0xc85f_7c01, 0x9100_1c21, 0xc802_7c01];
    let excl_bytes: Vec<u8> = excl_words.into_iter().flat_map(u32::to_le_bytes).collect();
    let excl_art = Compiler::compile_with(
        Source::new(Isa::A64, 0x9000, excl_bytes).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    assert!(excl_art.has_a64_exclusive());
    let mut frame = Frame::new(Isa::A64);
    frame.gpr[0] = PAGE + 64;
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome = unsafe {
        execution.run_single_step(&excl_art, &mut frame, window_base, alias_pool.clone())
    }
    .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    assert_eq!(frame.gpr[1], 48);
    assert_eq!(
        frame.gpr[2], 0,
        "STXR must succeed under AtomicSync/PreResolved"
    );
    assert_eq!(unsafe { ((va_p0 + 64) as *const u64).read_unaligned() }, 48);

    // 2. 跨 4 KiB 边界 `LD1 {V0.16B, V1.16B}, [X0], #32`（16B 在 P0，16B 在 P1，含后变址写回）。
    let mut expected_v0 = [0u8; 16];
    let mut expected_v1 = [0u8; 16];
    for i in 0..16 {
        expected_v0[i] = 0x10 + i as u8;
        expected_v1[i] = 0x80 + i as u8;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(expected_v0.as_ptr(), (va_p0 + PAGE - 16) as *mut u8, 16);
        std::ptr::copy_nonoverlapping(expected_v1.as_ptr(), va_p1 as *mut u8, 16);
    }
    let ld1_art = Compiler::compile_with(
        Source::new(Isa::A64, 0x9010, 0x4cdf_a000u32.to_le_bytes().as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let mut frame = Frame::new(Isa::A64);
    frame.gpr[0] = 2 * PAGE - 16;
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome =
        unsafe { execution.run_single_step(&ld1_art, &mut frame, window_base, alias_pool.clone()) }
            .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    assert_eq!(frame.q[0], expected_v0);
    assert_eq!(frame.q[1], expected_v1);
    assert_eq!(
        frame.gpr[0],
        2 * PAGE + 16,
        "LD1 post-index must advance X0 by 32"
    );

    // 3. 跨 4 KiB 边界交织 `ST2 {V2.8B, V3.8B}, [X0]`（8B 在 P0，8B 在 P1）。
    let st2_art = Compiler::compile_with(
        Source::new(Isa::A64, 0x9014, 0x0c00_8002u32.to_le_bytes().as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let mut frame = Frame::new(Isa::A64);
    frame.gpr[0] = 2 * PAGE - 8;
    frame.q[2][..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    frame.q[3][..8].copy_from_slice(&[0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8]);
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome =
        unsafe { execution.run_single_step(&st2_art, &mut frame, window_base, alias_pool) }
            .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    let mut actual = [0u8; 16];
    unsafe {
        std::ptr::copy_nonoverlapping((va_p0 + PAGE - 8) as *const u8, actual.as_mut_ptr(), 8);
        std::ptr::copy_nonoverlapping(va_p1 as *const u8, actual.as_mut_ptr().add(8), 8);
    }
    assert_eq!(
        actual,
        [
            1, 0xa1, 2, 0xa2, 3, 0xa3, 4, 0xa4, 5, 0xa5, 6, 0xa6, 7, 0xa7, 8, 0xa8
        ]
    );
}

#[test]
fn x64_cross_4k_push_pop_and_p1_fault_rsp_rollback_on_m2() {
    let mut execution = ExecutionThread::new().unwrap();
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 32, 32);

    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    unsafe { space.map(Fixture::arguments(2 * PAGE, PAGE, RW, PRIVATE, 0)) }.unwrap();
    let va_p0 = translate(&space, PAGE);
    let va_p1 = translate(&space, 2 * PAGE);
    assert_ne!(va_p0 + PAGE, va_p1);

    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    let window_base = space.window_base().unwrap();
    let window_size = space.capacity().unwrap();
    let page_table = space.page_table_base();
    let alias_pool = space.alias_pool_range();

    // x64 `PUSH RAX`（0x50）与 `POP RBX`（0x5b）跨 4 KiB M2 边界（RSP = 0x2004 -> 写入 0x1ffc..0x2004）。
    let push_rax = Compiler::compile_with(
        Source::new(Isa::X64, 0xa000, [0x50u8].as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let pop_rbx = Compiler::compile_with(
        Source::new(Isa::X64, 0xa001, [0x5bu8].as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let mut frame = Frame::new(Isa::X64);
    frame.gpr[0] = 0x1234_5678_9abc_def0; // RAX
    frame.gpr[4] = 2 * PAGE + 4; // RSP
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome = unsafe {
        execution.run_single_step(&push_rax, &mut frame, window_base, alias_pool.clone())
    }
    .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    assert_eq!(frame.gpr[4], 2 * PAGE - 4);

    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome =
        unsafe { execution.run_single_step(&pop_rbx, &mut frame, window_base, alias_pool.clone()) }
            .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
    );
    assert_eq!(
        frame.gpr[3], 0x1234_5678_9abc_def0,
        "POP RBX must read back pushed value"
    );
    assert_eq!(frame.gpr[4], 2 * PAGE + 4);

    // P1 降权为只读：`PUSH RAX` 必须在 P1 精确报 SlowWrite（guest_ea == 0x2000），RSP 回滚至 0x2004 且不部分写 P0。
    unsafe { space.protect(2 * PAGE, PAGE, libc::PROT_READ) }.unwrap();
    let sentinel: u32 = 0x55aa_33cc;
    unsafe { ((va_p0 + PAGE - 4) as *mut u32).write_unaligned(sentinel) };
    let mut frame = Frame::new(Isa::X64);
    frame.gpr[0] = 0xffff_0000_ffff_0000;
    frame.gpr[4] = 2 * PAGE + 4;
    frame.window_size = window_size;
    frame.page_table = page_table;
    let outcome =
        unsafe { execution.run_single_step(&push_rax, &mut frame, window_base, alias_pool) }
            .unwrap();
    assert_eq!(
        outcome,
        NativeOutcome::SoftMmuTrap {
            kind: SoftMmuTrapKind::SlowWrite,
            guest_ea: 2 * PAGE,
        }
    );
    assert_eq!(
        frame.gpr[4],
        2 * PAGE + 4,
        "RSP must roll back on P1 write fault"
    );
    assert_eq!(
        unsafe { ((va_p0 + PAGE - 4) as *const u32).read_unaligned() },
        sentinel,
        "P0 must remain untouched on P1 fault"
    );
}

#[test]
fn single_step_sigbus_on_truncated_file_in_alias_pool_reports_exact_guest_addr() {
    let mut execution = ExecutionThread::new().unwrap();
    // 1 页（4 KiB）文件映射 6 页（0x1000..0x7000，文件偏移 0..24576）：在真实 16 KiB 宿主内核上，
    // 4 KiB 文件仍占满整个 16 KiB folio [0..16384)，须访问文件偏移 >= 16384（5*PAGE+0x138）才能在
    // 4 KiB 与 16 KiB 内核上都稳定触发真实硬件 SIGBUS。
    let file = Fixture::opened(1, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 32, 32);

    unsafe {
        space.map(Fixture::arguments(
            PAGE,
            6 * PAGE,
            libc::PROT_READ,
            PRIVATE,
            0,
        ))
    }
    .unwrap();
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    // `LDR W1, [X0]`
    let ldr_w1 = Compiler::compile_with(
        Source::new(Isa::A64, 0xb000, 0xb940_0001u32.to_le_bytes().as_slice()).unwrap(),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let mut frame = Frame::new(Isa::A64);
    let fault_guest = 5 * PAGE + 0x138;
    frame.gpr[0] = fault_guest;
    frame.window_size = space.capacity().unwrap();
    frame.page_table = space.page_table_base();
    let outcome = unsafe {
        execution.run_single_step(
            &ldr_w1,
            &mut frame,
            space.window_base().unwrap(),
            space.alias_pool_range(),
        )
    }
    .unwrap();
    let NativeOutcome::Stop(Stop::Fault(fault)) = outcome else {
        panic!("expected exact SIGBUS fault from AliasPool SingleStep, got {outcome:?}");
    };
    assert_eq!(fault.signal(), libc::SIGBUS);
    assert_eq!(
        fault.address(),
        fault_guest,
        "SIGBUS si_addr must recover bit-exact guest offset inside AliasPool"
    );
}

#[test]
fn gate_enter_and_leave_translate_disjoint_m2_pages_via_page_table() {
    let _exec = ExecutionThread::new().unwrap();
    let file = Fixture::opened(4, &[rustix::fs::OFlags::RDWR])
        .pop()
        .unwrap();
    let mut space = sim_space(Fixture::table(file), 32, 32);

    // 将 ExecutionStateView 与 ExecutionRegisters 放在两个不连续 M2 页并跨越页边界。
    Fixture::anonymous(&mut space, PAGE, PAGE, RW);
    unsafe { space.map(Fixture::arguments(2 * PAGE, PAGE, RW, PRIVATE, 0)) }.unwrap();
    let va_p0 = translate(&space, PAGE);
    let va_p1 = translate(&space, 2 * PAGE);
    assert_ne!(va_p0 + PAGE, va_p1);

    let view_addr = 2 * PAGE - 16; // 40B view 跨越 0x1ff0..0x2018
    let regs_addr = PAGE + 0x100;
    let segs_addr = PAGE + 0x400;
    let fp_addr = 2 * PAGE + 0x200;

    let mut regs = ExecutionRegisters::default();
    regs.gpr[0] = 0xfeed_face_dead_beef;
    regs.pc = 0x40_1234;
    let segs = ExecutionSegments::default();
    let fp = ExecutionFloatingPoint::default();
    let view = ExecutionStateView {
        registers: regs_addr,
        segments: segs_addr,
        floating_point: fp_addr,
        flags: 0,
        doorbell: 0,
    };

    unsafe {
        std::ptr::copy_nonoverlapping(view.as_bytes().as_ptr(), (va_p0 + PAGE - 16) as *mut u8, 16);
        std::ptr::copy_nonoverlapping(
            view.as_bytes().as_ptr().add(16),
            va_p1 as *mut u8,
            view.as_bytes().len() - 16,
        );
        std::ptr::copy_nonoverlapping(
            regs.as_bytes().as_ptr(),
            (va_p0 + 0x100) as *mut u8,
            regs.as_bytes().len(),
        );
        std::ptr::copy_nonoverlapping(
            segs.as_bytes().as_ptr(),
            (va_p0 + 0x400) as *mut u8,
            segs.as_bytes().len(),
        );
        std::ptr::copy_nonoverlapping(
            fp.as_bytes().as_ptr(),
            (va_p1 + 0x200) as *mut u8,
            fp.as_bytes().len(),
        );
    }

    let mut frame = Frame::new(Isa::A64);
    frame.window_base = space.window_base().unwrap();
    frame.window_size = space.capacity().unwrap();
    frame.page_table = space.page_table_base();
    frame.allowed_isa = asl_abi_shim::EXECUTION_ISA_X64;
    frame.gpr[0] = view_addr;
    frame.gpr[30] = 0x5000;
    frame.sp = 0x6000;

    unsafe { Gate::enter(&mut frame) }.unwrap();
    assert_eq!(frame.isa(), Isa::X64);
    assert_eq!(frame.gpr[0], 0xfeed_face_dead_beef);
    assert_eq!(frame.pc, 0x40_1234);

    // 修改 RAX 后经 Gate::leave 写回 M2 寄存器视图。
    frame.gpr[0] = 0x0102_0304_0506_0708;
    unsafe {
        Gate::leave(
            &mut frame,
            asl_abi_shim::ExecutionEvent {
                exit: asl_abi_shim::ExecutionExit::Syscall,
                detail: 0,
            },
        )
    }
    .unwrap();
    assert_eq!(frame.isa(), Isa::A64);
    let written_rax = unsafe { ((va_p0 + 0x100) as *const u64).read_unaligned() };
    assert_eq!(written_rax, 0x0102_0304_0506_0708);
}
