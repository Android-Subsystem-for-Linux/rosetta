//! 模拟 16 KiB 端到端去优化与快路径执行测试：
//! 1. `DEOPT_THRESHOLD = 24` 阈值前冷单步、达阈值后去优化并启用快慢分流与块级 SP 缓存；
//! 2. Block-Entry Fast/Slow Split `memcpy` 循环覆盖纯 Uniform、纯 Mixed 与 Uniform→Mixed 跨界无活锁；
//! 3. A64 同块 `[sp, #off]` 批量去优化 + Block SP Cache 单次重编在 M2 栈上零故障执行。
use super::*;
use crate::{
    frontend::Scan,
    ir::ExitKind,
    runtime::{
        ExecutionThread, Stop,
        files::Table,
        memory::{AddressSpace, subpage::SubpageTable},
        signal::NativeOutcome,
    },
    soft_mmu::PTE_ALIAS_RESIDENT,
    state::Frame,
};
use std::{
    fs::File,
    io::Write,
    os::fd::OwnedFd,
    sync::atomic::{AtomicU64, Ordering},
};

const PAGE: u64 = AddressSpace::PAGE_SIZE;
const H16K: u64 = 16384;
const SIM_CAPACITY: usize = 64 * PAGE as usize;
const SIM_STUB: u64 = 1 << 47;
const RW: i32 = libc::PROT_READ | libc::PROT_WRITE;
const PRIVATE: i32 = libc::MAP_FIXED | libc::MAP_PRIVATE;

fn opened_file(pages: usize) -> OwnedFd {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "shim-subpage-deopt-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut writer = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    for page in 0..pages {
        writer
            .write_all(&vec![page as u8 + 1; PAGE as usize])
            .unwrap();
    }
    let fd = rustix::fs::open(
        &path,
        rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    std::fs::remove_file(path).unwrap();
    fd
}

fn sim_space() -> AddressSpace {
    let table = Arc::new(Table::seeded(10, 1, Arc::new(opened_file(4))).unwrap());
    AddressSpace::new_simulated_16k(
        SIM_CAPACITY,
        SIM_STUB..SIM_STUB + 2 * H16K,
        table,
        32 * H16K as usize,
        32,
    )
    .unwrap()
}

fn map_anon(space: &mut AddressSpace, start: u64, length: u64) {
    // SAFETY: 测试独占地址空间，尚无运行中的执行者。
    unsafe {
        space
            .map([
                start,
                length,
                RW as u64,
                (PRIVATE | libc::MAP_ANONYMOUS) as u64,
                0,
                0,
            ])
            .unwrap();
    }
}

fn map_private_file(space: &mut AddressSpace, start: u64, length: u64, offset: u64) {
    // SAFETY: 测试独占地址空间，尚无运行中的执行者。
    unsafe {
        space
            .map([start, length, RW as u64, PRIVATE as u64, 10, offset])
            .unwrap();
    }
}

fn translate(space: &AddressSpace, guest_addr: u64) -> u64 {
    let pte = space.pte_for(guest_addr).expect("guest addr in bounds");
    if pte == 0 {
        return space.window_base().unwrap() + guest_addr;
    }
    assert_ne!(pte & PTE_ALIAS_RESIDENT, 0);
    SubpageTable::translate_host(space.window_base().unwrap(), guest_addr, pte)
}

fn a64_source(entry: u64, words: &[u32]) -> Source {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    Source::new(Isa::A64, entry, bytes).unwrap()
}

fn compile_code_entry(code: &mut Code, source: &Source, target: Target) -> Arc<Executable> {
    let Scan::Complete(block) =
        Block::scan(source.start(), source.clone(), target.guest_a64()).unwrap()
    else {
        panic!("expected complete block at {:#x}", source.start());
    };
    let plan = code.soft_mmu_plan(source);
    let mode = plan
        .as_ref()
        .map_or(SoftMmuMode::Direct, SoftMmuMode::Deopt);
    let prepared = code
        .translator
        .translate_with_mode(block, target, false, mode, None)
        .unwrap();
    let exec = code.publish_prepared(prepared).unwrap();
    code.admit_native(&exec).unwrap();
    exec
}

fn prepare_frame(frame: &mut Frame, space: &AddressSpace) {
    frame.window_size = space.capacity().unwrap();
    frame.page_table = space.page_table_base();
}

fn run_hosted(
    execution: &mut ExecutionThread,
    space: &AddressSpace,
    code: &Executable,
    frame: &mut Frame,
    tables: Option<&JumpTables>,
) -> NativeOutcome {
    prepare_frame(frame, space);
    // SAFETY: 测试独占窗口、代码区与执行线程。
    unsafe {
        execution
            .execute_hosted(
                code,
                frame,
                space.window_base().unwrap(),
                tables,
                space.alias_pool_range(),
                false,
            )
            .unwrap()
    }
}

fn run_step(
    execution: &mut ExecutionThread,
    space: &AddressSpace,
    artifact: &Artifact,
    frame: &mut Frame,
) -> NativeOutcome {
    prepare_frame(frame, space);
    // SAFETY: 测试独占窗口、单步暂存页与执行线程。
    unsafe {
        execution
            .run_single_step(
                artifact,
                frame,
                space.window_base().unwrap(),
                space.alias_pool_range(),
            )
            .unwrap()
    }
}

#[test]
fn deopt_threshold_single_steps_below_24_and_deopts_on_24th_hit() {
    let mut execution = ExecutionThread::new().unwrap();
    let mut space = sim_space();
    // 构造 M2 宿主页 [0..16 KiB)：0x1000 匿名 RW + 0x2000 私有文件 RW（主窗口 PROT_NONE）。
    map_anon(&mut space, PAGE, PAGE);
    map_private_file(&mut space, 2 * PAGE, PAGE, 0);
    let data_va = translate(&space, PAGE + 0x20);
    // SAFETY: `data_va` 指向驻留的 M2 RW 别名槽内 8 字节对齐地址。
    unsafe { (data_va as *mut u64).write_unaligned(0x1000) };

    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let mut code = Code::new_with_subpage(target, Code::ARENA_BYTES, None, true).unwrap();

    // 0x8000: ldr x1, [x0]; add x1, x1, #1; ret
    let words = [0xf940_0001u32, 0x9100_0421, 0xd65f_03c0];
    let source = a64_source(0x8000, &words);
    let direct = compile_code_entry(&mut code, &source, target);
    assert!(!direct.has_soft_mmu());
    assert_eq!(Code::DEOPT_THRESHOLD, 24);

    let single_ldr = Compiler::compile_with(
        a64_source(0x8000, &[words[0]]),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();

    // 前 23 次命中保持 Direct 产物并经冷 SingleStep 推进，不触发去优化。
    for hit in 1..Code::DEOPT_THRESHOLD {
        let mut frame = Frame::new(Isa::A64);
        frame.pc = 0x8000;
        frame.gpr[0] = PAGE + 0x20;
        frame.gpr[30] = 0xdead0;
        let NativeOutcome::NativeFault {
            fault,
            block_id,
            block_entry,
            block_isa,
            has_a64_exclusive,
            has_soft_mmu,
        } = run_hosted(&mut execution, &space, &direct, &mut frame, None)
        else {
            panic!("hit {hit}: expected NativeFault on M2 main window");
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!(frame.pc, 0x8000);
        let (newly, already) = code
            .handle_mixed_fault_deopt(
                block_entry,
                block_isa,
                block_id,
                frame.pc,
                has_a64_exclusive,
                has_soft_mmu,
            )
            .unwrap();
        assert!(!newly && !already, "hit {hit} must stay below threshold");
        assert!(code.get(0x8000, Isa::A64).is_some());

        let step = run_step(&mut execution, &space, &single_ldr, &mut frame);
        assert_eq!(
            step,
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
        );
        assert_eq!((frame.pc, frame.gpr[1]), (0x8004, 0x1000));
    }

    // 第 24 次命中触发去优化，撤销 Direct 产物并按开启快慢分流与 SP 缓存的计划重编。
    let mut frame = Frame::new(Isa::A64);
    frame.pc = 0x8000;
    frame.gpr[0] = PAGE + 0x20;
    frame.gpr[30] = 0xdead0;
    let NativeOutcome::NativeFault {
        block_id,
        block_entry,
        block_isa,
        has_a64_exclusive,
        has_soft_mmu,
        ..
    } = run_hosted(&mut execution, &space, &direct, &mut frame, None)
    else {
        panic!("24th hit must fault Direct block");
    };
    let (newly, already) = code
        .handle_mixed_fault_deopt(
            block_entry,
            block_isa,
            block_id,
            frame.pc,
            has_a64_exclusive,
            has_soft_mmu,
        )
        .unwrap();
    assert!(newly && already);
    assert!(code.get(0x8000, Isa::A64).is_none());

    let plan = code.soft_mmu_plan(&source).expect("deopted SoftMmuPlan");
    assert!(plan.allow_fast_slow_split && plan.allow_sp_cache);
    let deopted = compile_code_entry(&mut code, &source, target);
    assert!(deopted.has_soft_mmu());

    // 重编后的产物直接零故障在原生码完成 M2 访存并返回预期结果。
    let outcome = run_hosted(&mut execution, &space, &deopted, &mut frame, None);
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Return))
    );
    assert_eq!((frame.pc, frame.gpr[1]), (0xdead0, 0x1001));
}

#[test]
fn fast_slow_split_memcpy_loop_runs_uniform_mixed_and_uniform_to_mixed_without_livelock() {
    let mut execution = ExecutionThread::new().unwrap();
    let mut space = sim_space();
    // Uniform 16 KiB [0x4000..0x8000)（PTE == 0）+ 紧邻 M2 [0x8000..0xc000)（0x8000 匿名 + 0x9000 文件）。
    map_anon(&mut space, 4 * PAGE, H16K);
    map_anon(&mut space, 8 * PAGE, PAGE);
    map_private_file(&mut space, 9 * PAGE, PAGE, 0);
    assert_eq!(space.pte_for(4 * PAGE).unwrap(), 0);
    assert_eq!(space.pte_for(7 * PAGE).unwrap(), 0);
    assert_ne!(space.pte_for(8 * PAGE).unwrap(), 0);
    assert_ne!(space.pte_for(9 * PAGE).unwrap(), 0);

    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let mut code = Code::new_with_subpage(target, Code::ARENA_BYTES, None, true).unwrap();
    code.record_deopt_pcs(&[0x1000, 0x1004]);

    // 0x1000: ldr x3, [x1], #8; str x3, [x0], #8; subs x2, x2, #8; b.ne 0x1000; ret
    let words = [
        0xf840_8423u32,
        0xf800_8403,
        0xf100_2042,
        0x54ff_ffa1,
        0xd65f_03c0,
    ];
    let split_loop = compile_code_entry(&mut code, &a64_source(0x1000, &words), target);
    let split_tail = compile_code_entry(&mut code, &a64_source(0x1004, &words[1..]), target);
    assert!(split_loop.has_soft_mmu());
    let single_ldr = Compiler::compile_with(
        a64_source(0x1000, &[words[0]]),
        target,
        SoftMmuMode::SingleStep,
    )
    .unwrap();
    let tables = code.tables();

    let write_pattern = |space: &AddressSpace, guest: u64, seed: u8, len: usize| {
        for i in 0..len {
            let va = translate(space, guest + i as u64);
            // SAFETY: 测试写入已映射可写 guest 字节。
            unsafe { (va as *mut u8).write_volatile(seed.wrapping_add(i as u8)) };
        }
    };
    let read_bytes = |space: &AddressSpace, guest: u64, len: usize| -> Vec<u8> {
        (0..len)
            .map(|i| {
                let va = translate(space, guest + i as u64);
                // SAFETY: 测试读取已映射可读 guest 字节。
                unsafe { (va as *const u8).read_volatile() }
            })
            .collect()
    };

    // 1. 纯 Uniform (0x4000 -> 0x5000, 64B)：块首守卫命中 Fast Body，零故障全速完成。
    write_pattern(&space, 4 * PAGE, 0x10, 64);
    let mut frame = Frame::new(Isa::A64);
    frame.pc = 0x1000;
    frame.gpr[0] = 5 * PAGE;
    frame.gpr[1] = 4 * PAGE;
    frame.gpr[2] = 64;
    frame.gpr[30] = 0xdead0;
    let outcome = run_hosted(
        &mut execution,
        &space,
        &split_loop,
        &mut frame,
        Some(&tables),
    );
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Return))
    );
    assert_eq!((frame.pc, frame.gpr[2]), (0xdead0, 0));
    assert_eq!(
        read_bytes(&space, 5 * PAGE, 64),
        read_bytes(&space, 4 * PAGE, 64)
    );

    // 2. 纯 Mixed (0x8000 -> 0x9000, 64B)：块首守卫进入 Slow Body，零故障跨越不连续 M2 别名槽完成。
    write_pattern(&space, 8 * PAGE, 0x50, 64);
    let mut frame = Frame::new(Isa::A64);
    frame.pc = 0x1000;
    frame.gpr[0] = 9 * PAGE;
    frame.gpr[1] = 8 * PAGE;
    frame.gpr[2] = 64;
    frame.gpr[30] = 0xdead0;
    let outcome = run_hosted(
        &mut execution,
        &space,
        &split_loop,
        &mut frame,
        Some(&tables),
    );
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Return))
    );
    assert_eq!((frame.pc, frame.gpr[2]), (0xdead0, 0));
    assert_eq!(
        read_bytes(&space, 9 * PAGE, 64),
        read_bytes(&space, 8 * PAGE, 64)
    );

    // 3. Uniform -> Mixed 跨页边界 (src = 0x7fe0 跨入 M2 0x8000 -> dst = 0x6000, 64B)：
    //    前 32B 在 Fast Body 全速完成；在 0x8000 仅触发 1 次过渡故障，单步推进后经尾段回跳 0x1000
    //    由块首守卫转入 Slow Body 零故障收尾，证明无活锁且有界 <= 1 次过渡故障。
    write_pattern(&space, 8 * PAGE - 32, 0x80, 32);
    write_pattern(&space, 8 * PAGE, 0xa0, 32);
    let mut expected = read_bytes(&space, 8 * PAGE - 32, 32);
    expected.extend_from_slice(&read_bytes(&space, 8 * PAGE, 32));

    let mut frame = Frame::new(Isa::A64);
    frame.pc = 0x1000;
    frame.gpr[0] = 6 * PAGE;
    frame.gpr[1] = 8 * PAGE - 32;
    frame.gpr[2] = 64;
    frame.gpr[30] = 0xdead0;

    let mut transition_faults = 0u32;
    let mut steps = 0u32;
    loop {
        steps += 1;
        assert!(
            steps <= 8,
            "Uniform->Mixed loop exceeded bounded step limit"
        );
        let entry = match frame.pc {
            0x1000 => &split_loop,
            0x1004 => &split_tail,
            other => panic!("unexpected pc={other:#x}"),
        };
        match run_hosted(&mut execution, &space, entry, &mut frame, Some(&tables)) {
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Return)) if frame.pc == 0xdead0 => break,
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Jump | ExitKind::Fallthrough)) => continue,
            NativeOutcome::NativeFault {
                fault,
                block_id,
                block_entry,
                block_isa,
                has_a64_exclusive,
                has_soft_mmu,
            } => {
                assert_eq!(fault.signal(), libc::SIGSEGV);
                assert_eq!(frame.pc, 0x1000);
                assert_eq!(frame.gpr[1], 8 * PAGE);
                transition_faults += 1;
                let (newly, already) = code
                    .handle_mixed_fault_deopt(
                        block_entry,
                        block_isa,
                        block_id,
                        frame.pc,
                        has_a64_exclusive,
                        has_soft_mmu,
                    )
                    .unwrap();
                assert!(!newly && already && has_soft_mmu);
                let step = run_step(&mut execution, &space, &single_ldr, &mut frame);
                assert_eq!(
                    step,
                    NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough))
                );
                assert_eq!((frame.pc, frame.gpr[1]), (0x1004, 8 * PAGE + 8));
            }
            other => panic!("unexpected outcome during Uniform->Mixed transition: {other:?}"),
        }
    }
    assert_eq!(
        transition_faults, 1,
        "Uniform->Mixed backward loop must incur at most 1 transition fault"
    );
    assert_eq!(frame.gpr[2], 0);
    assert_eq!(read_bytes(&space, 6 * PAGE, 64), expected);
}

#[test]
fn a64_sp_batch_deopt_and_block_sp_cache_compile_once_on_m2_stack() {
    let mut execution = ExecutionThread::new().unwrap();
    let mut space = sim_space();
    // M2 栈页 [0x1000..0x2000)（主窗口 PROT_NONE，驻留 AliasPool）。
    map_anon(&mut space, PAGE, PAGE);
    map_private_file(&mut space, 2 * PAGE, PAGE, 0);
    assert_ne!(space.pte_for(PAGE).unwrap(), 0);

    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    let mut code = Code::new_with_subpage(target, Code::ARENA_BYTES, None, true).unwrap();

    // 同块 4 条 [sp, #off] 访存（SP 不变，偏移落同一 4 KiB 页）：
    // 0x9000: str x0, [sp, #16]; 0x9004: str x1, [sp, #24];
    // 0x9008: ldr x2, [sp, #16]; 0x900c: ldr x3, [sp, #24]; 0x9010: add x0, x2, x3; 0x9014: ret
    let sp_words = [
        0xf900_0be0u32,
        0xf900_0fe1,
        0xf940_0be2,
        0xf940_0fe3,
        0x8b03_0040,
        0xd65f_03c0,
    ];
    let sp_src = a64_source(0x9000, &sp_words);
    let direct = compile_code_entry(&mut code, &sp_src, target);
    assert!(!direct.has_soft_mmu());

    // 触发首个 `[sp, #16]`（0x9000）跨过 DEOPT_THRESHOLD：同块全部 4 个 `[sp, #off]` PC 一次批量登记。
    for _ in 1..Code::DEOPT_THRESHOLD {
        let (newly, _) = code
            .handle_mixed_fault_deopt(0x9000, Isa::A64, direct.id(), 0x9000, false, false)
            .unwrap();
        assert!(!newly);
    }
    let (newly, already) = code
        .handle_mixed_fault_deopt(0x9000, Isa::A64, direct.id(), 0x9000, false, false)
        .unwrap();
    assert!(newly && already);
    assert!(code.get(0x9000, Isa::A64).is_none());

    let plan = code
        .soft_mmu_plan(&sp_src)
        .expect("batch SP deopt must populate SoftMmuPlan");
    assert_eq!(
        plan.deopt_pcs,
        BTreeSet::from([0x9000, 0x9004, 0x9008, 0x900c]),
        "all 4 [sp, #off] PCs in the block must be batch-deopted together"
    );
    assert!(plan.allow_sp_cache);

    // 单次重编后在 M2 栈上零故障执行全部 4 次栈访存，且保留硬件 SP 与 NZCV。
    let deopted = compile_code_entry(&mut code, &sp_src, target);
    assert!(deopted.has_soft_mmu());

    let mut frame = Frame::new(Isa::A64);
    frame.pc = 0x9000;
    frame.sp = PAGE + 0x100;
    frame.gpr[0] = 0x1122_3344_5566_7788;
    frame.gpr[1] = 0x0102_0304_0506_0708;
    frame.gpr[30] = 0xdead0;
    frame.flags = 0xa000_0000;
    let outcome = run_hosted(&mut execution, &space, &deopted, &mut frame, None);
    assert_eq!(
        outcome,
        NativeOutcome::Stop(Stop::Boundary(ExitKind::Return)),
        "single-recompiled Block SP Cache must execute all 4 M2 stack accesses with zero faults"
    );
    assert_eq!(frame.pc, 0xdead0);
    assert_eq!(frame.sp, PAGE + 0x100);
    assert_eq!(frame.flags & Frame::NZCV_MASK, 0xa000_0000);
    assert_eq!(
        frame.gpr[0],
        0x1122_3344_5566_7788u64 + 0x0102_0304_0506_0708
    );
    let slot0_va = translate(&space, PAGE + 0x110);
    let slot1_va = translate(&space, PAGE + 0x118);
    // SAFETY: 核对 M2 别名槽内已写回的两个 8 字节栈槽。
    unsafe {
        assert_eq!(
            (slot0_va as *const u64).read_unaligned(),
            0x1122_3344_5566_7788
        );
        assert_eq!(
            (slot1_va as *const u64).read_unaligned(),
            0x0102_0304_0506_0708
        );
    }

    // 反向校验：若同块含非 SP 访存（0xa000: ldr x4, [x5]）与 [sp, #16]（0xa004），
    // 非 SP 访存达阈值时绝不误把 Uniform 栈访存批量拉入 deopt_pcs。
    let mixed_words = [0xf940_00a4u32, 0xf900_0be4, 0xd65f_03c0];
    let mixed_src = a64_source(0xa000, &mixed_words);
    let mixed_direct = compile_code_entry(&mut code, &mixed_src, target);
    for _ in 0..Code::DEOPT_THRESHOLD {
        let _ = code
            .handle_mixed_fault_deopt(0xa000, Isa::A64, mixed_direct.id(), 0xa000, false, false)
            .unwrap();
    }
    assert!(code.is_deopted(0xa000));
    assert!(
        !code.is_deopted(0xa004),
        "non-SP Mixed fault must not batch-deopt unrelated [sp, #off] stack accesses"
    );
}
