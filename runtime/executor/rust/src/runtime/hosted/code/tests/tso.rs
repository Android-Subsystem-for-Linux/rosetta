//! 托管 x64 TSO 非对齐 `SIGBUS/BUS_ADRALN` 自愈、16 KiB AliasPool 优先判定与 `Code::record_tso_unaligned` 回归测试。

use super::*;
use crate::{
    frontend::Scan,
    ir::ExitKind,
    runtime::{
        Arena, ExecutionThread, Stop,
        files::Table,
        memory::{AddressSpace, subpage::SubpageTable},
        signal::{NativeOutcome, TsoUnalignedBlock},
    },
    soft_mmu::PTE_ALIAS_RESIDENT,
    state::Frame,
    target::{X64AddressWidth, X64TsoMode},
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
        "shim-tso-unaligned-{}-{}",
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

fn host_x64_tso_target(mode: X64TsoMode) -> Target {
    let host = Arena::host_features();
    Target::new(host, host)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48)
        .with_x64_tso(mode)
}

fn publish_x64_with_tso(
    code: &mut Code,
    source: &Source,
    target: Target,
    soft_mmu: SoftMmuMode,
) -> Arc<Executable> {
    let Scan::Complete(block) =
        Block::scan(source.start(), source.clone(), target.guest_a64()).unwrap()
    else {
        panic!("expected complete x64 block at {:#x}", source.start());
    };
    let tso_plan = code.tso_unaligned_plan(source);
    let persistent = code.persistent(source, target);
    let prepared = code
        .translator
        .translate_with_mode(block, target, persistent, soft_mmu, tso_plan.as_ref())
        .unwrap();
    let exec = code.publish_prepared(prepared).unwrap();
    code.admit_native(&exec).unwrap();
    exec
}

fn run_hosted(
    execution: &mut ExecutionThread,
    space: &AddressSpace,
    code: &Executable,
    frame: &mut Frame,
) -> NativeOutcome {
    frame.window_size = space.capacity().unwrap();
    frame.page_table = space.page_table_base();
    // SAFETY: 测试独占地址空间、代码区与执行线程。
    unsafe {
        execution
            .execute_hosted(
                code,
                frame,
                space.window_base().unwrap(),
                None,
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
    frame.window_size = space.capacity().unwrap();
    frame.page_table = space.page_table_base();
    // SAFETY: 测试独占地址空间、单步暂存页与执行线程。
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
fn tso_unaligned_record_revokes_only_stale_or_first_hit_without_poisoning_rewritten() {
    let target = host_x64_tso_target(X64TsoMode::ScalarTso);
    let mut code = Code::new(target, Code::ARENA_BYTES, None).unwrap();
    // 0x8000: mov rax, [rdi]; mov [rsi], rax
    let source = Source::new(
        Isa::X64,
        0x8000,
        [0x48, 0x8b, 0x07, 0x48, 0x89, 0x06].as_slice(),
    )
    .unwrap();
    let first = publish_x64_with_tso(&mut code, &source, target, SoftMmuMode::Direct);
    assert!(code.persistent(&source, target));
    assert!(!code.has_tso_unaligned_in_page(0x8000));

    let first_block = Some(TsoUnalignedBlock {
        block_id: first.id(),
        block_entry: first.entry(),
        block_isa: first.isa(),
    });
    assert!(code.record_tso_unaligned(first_block, 0x8003).unwrap());
    assert!(code.is_tso_unaligned(0x8003));
    assert!(code.has_tso_unaligned_in_page(0x8000));
    assert!(!code.rewritten_page(0x8000));
    assert!(!code.persistent(&source, target));
    assert!(code.get(0x8000, Isa::X64).is_none());

    // 重编后发布的 Half-Barrier 产物不被陈旧 block_id 的并发重复上报误撤销。
    let healed = publish_x64_with_tso(&mut code, &source, target, SoftMmuMode::Direct);
    assert!(!code.record_tso_unaligned(first_block, 0x8003).unwrap());
    assert!(Arc::ptr_eq(&healed, &code.get(0x8000, Isa::X64).unwrap()));

    // 普通 Arena flush 保留 tso_unaligned_pcs，且空目录首次登记仍须推进 revision 以阻断并发陈旧发布。
    // SAFETY: 测试独占 Code，无运行中的执行者。
    unsafe { code.flush() }.unwrap();
    assert!(code.is_empty());
    assert!(code.is_tso_unaligned(0x8003));
    let rev_before = code.revision();
    assert!(code.record_tso_unaligned(None, 0x9000).unwrap());
    assert!(code.is_tso_unaligned(0x9000));
    assert_eq!(code.revision(), rev_before + 1);
    // 整窗 release_address_space 清空 tso_unaligned_pcs。
    // SAFETY: 同上。
    unsafe { code.release_address_space() }.unwrap();
    assert!(!code.is_tso_unaligned(0x8003));
    assert!(!code.is_tso_unaligned(0x9000));
}

#[test]
fn tso_unaligned_bus_adraln_self_heals_in_direct_alias_pool_and_single_step() {
    let mut execution = ExecutionThread::new().unwrap();
    let mut space = sim_space();
    // 构造 16 KiB Uniform 宿主页 [0x4000..0x8000)（Direct 主窗口）与 M2 Mixed 宿主页 [0..0x4000)（AliasPool）。
    map_anon(&mut space, PAGE, PAGE);
    map_private_file(&mut space, 2 * PAGE, PAGE, 0);
    map_anon(&mut space, H16K, H16K);

    // 跨 16 字节边界偏移（+0x0c）：即使宿主支持 FEAT_LSE2，8B STLR/STLUR/LDAPR/LDAPUR 仍触发硬件 BUS_ADRALN。
    let direct_addr = H16K + 0x0c;
    let alias_addr = PAGE + 0x0c;
    let sentinel = 0x1122_3344_5566_7788u64;
    let written_val = 0x8877_6655_4433_2211u64;
    // SAFETY: 映射内 8 字节可写区间。
    unsafe {
        (translate(&space, direct_addr) as *mut u64).write_unaligned(sentinel);
        (translate(&space, alias_addr) as *mut u64).write_unaligned(sentinel);
    }

    let target = host_x64_tso_target(X64TsoMode::ScalarTso);
    let mut code = Code::new_with_subpage(target, Code::ARENA_BYTES, None, true).unwrap();

    // 1. Direct 主窗口：mov rax, [rdi]; mov [rsi], rdx（0x8000 读、0x8003 写，均跨 16B 边界）。
    let source = Source::new(
        Isa::X64,
        0x8000,
        [0x48, 0x8b, 0x07, 0x48, 0x89, 0x16].as_slice(),
    )
    .unwrap();
    let mut exec = publish_x64_with_tso(&mut code, &source, target, SoftMmuMode::Direct);
    let mut frame = Frame::new(Isa::X64);
    frame.pc = 0x8000;
    frame.gpr[7] = direct_addr; // rdi
    frame.gpr[6] = direct_addr + 16; // rsi (也位于 +0x1c 跨 16B 边界)
    frame.gpr[2] = written_val; // rdx

    let host = Arena::host_features();
    let expected_scalar_heals = if host.lrcpc() { 2 } else { 1 };
    let mut healed_hits = 0usize;
    loop {
        match run_hosted(&mut execution, &space, &exec, &mut frame) {
            NativeOutcome::TsoUnaligned { block } => {
                healed_hits += 1;
                assert!(
                    healed_hits <= 2,
                    "must converge after healing load and store"
                );
                assert!(code.record_tso_unaligned(block, frame.pc).unwrap());
                exec = publish_x64_with_tso(&mut code, &source, target, SoftMmuMode::Direct);
            }
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough)) => break,
            other => panic!("unexpected Direct outcome: {other:?}"),
        }
    }
    assert_eq!(healed_hits, expected_scalar_heals);
    assert_eq!(frame.pc, 0x8006);
    assert_eq!(frame.gpr[0], sentinel);
    // SAFETY: 映射内可读。
    let stored = unsafe { (translate(&space, direct_addr + 16) as *const u64).read_unaligned() };
    assert_eq!(stored, written_val);

    // 2. 16 KiB AliasPool（M2 Mixed 页）：Deopt Arena 产物与 SingleStep 暂存产物均优先返回 TsoUnaligned，
    //    绝不误入 AliasBusRetry 或 SIGBUS 终止进程。
    let alias_source = Source::new(
        Isa::X64,
        0x9000,
        [0x48, 0x8b, 0x07, 0x48, 0x89, 0x16].as_slice(),
    )
    .unwrap();
    let soft_mmu_plan = SoftMmuPlan {
        deopt_pcs: BTreeSet::from([0x9000, 0x9003]),
        allow_fast_slow_split: false,
        allow_sp_cache: false,
    };
    let mut alias_exec = publish_x64_with_tso(
        &mut code,
        &alias_source,
        target,
        SoftMmuMode::Deopt(&soft_mmu_plan),
    );
    let mut alias_frame = Frame::new(Isa::X64);
    alias_frame.pc = 0x9000;
    alias_frame.gpr[7] = alias_addr;
    alias_frame.gpr[6] = alias_addr + 16;
    alias_frame.gpr[2] = written_val;

    let mut alias_heals = 0usize;
    loop {
        match run_hosted(&mut execution, &space, &alias_exec, &mut alias_frame) {
            NativeOutcome::TsoUnaligned { block } => {
                alias_heals += 1;
                assert!(alias_heals <= 2, "AliasPool deopt must converge");
                assert!(code.record_tso_unaligned(block, alias_frame.pc).unwrap());
                alias_exec = publish_x64_with_tso(
                    &mut code,
                    &alias_source,
                    target,
                    SoftMmuMode::Deopt(&soft_mmu_plan),
                );
            }
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough)) => break,
            other => panic!("AliasPool BUS_ADRALN must not misroute: {other:?}"),
        }
    }
    assert_eq!(alias_heals, expected_scalar_heals);
    assert_eq!(alias_frame.pc, 0x9006);
    assert_eq!(alias_frame.gpr[0], sentinel);
    // SAFETY: M2 别名槽内可读。
    let alias_stored =
        unsafe { (translate(&space, alias_addr + 16) as *const u64).read_unaligned() };
    assert_eq!(alias_stored, written_val);

    // 3. SingleStep 暂存产物访问 M2 AliasPool 非对齐写（0xa000: mov [rsi], rdx）。
    let step_source = Source::new(Isa::X64, 0xa000, [0x48, 0x89, 0x16].as_slice()).unwrap();
    let mut step_artifact =
        Compiler::compile_with_tso(step_source.clone(), target, SoftMmuMode::SingleStep, None)
            .unwrap();
    let mut step_frame = Frame::new(Isa::X64);
    step_frame.pc = 0xa000;
    step_frame.gpr[6] = alias_addr + 32;
    step_frame.gpr[2] = sentinel;
    let mut step_healed = false;
    loop {
        match run_step(&mut execution, &space, &step_artifact, &mut step_frame) {
            NativeOutcome::TsoUnaligned { block } => {
                assert!(block.is_none(), "SingleStep carries no Arena block");
                assert!(!step_healed, "SingleStep must converge in one recompile");
                step_healed = true;
                let unaligned = BTreeSet::from([0xa000u64]);
                step_artifact = Compiler::compile_with_tso(
                    step_source.clone(),
                    target,
                    SoftMmuMode::SingleStep,
                    Some(&unaligned),
                )
                .unwrap();
            }
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough)) => break,
            other => panic!("SingleStep BUS_ADRALN must self-heal: {other:?}"),
        }
    }
    assert!(
        step_healed,
        "unaligned 64-bit STLR/STLUR in SingleStep must self-heal"
    );
    // SAFETY: M2 别名槽内可读。
    let step_stored =
        unsafe { (translate(&space, alias_addr + 32) as *const u64).read_unaligned() };
    assert_eq!(step_stored, sentinel);

    // 4. 非对齐访问未映射页：若硬件先报 Alignment Fault 则自愈降级后应精准交付 SIGSEGV（绝不留为 SIGBUS）。
    let unmapped_source = Source::new(Isa::X64, 0xb000, [0x48, 0x8b, 0x07].as_slice()).unwrap();
    let mut unmapped_exec =
        publish_x64_with_tso(&mut code, &unmapped_source, target, SoftMmuMode::Direct);
    let mut unmapped_frame = Frame::new(Isa::X64);
    unmapped_frame.pc = 0xb000;
    unmapped_frame.gpr[7] = 0x2_000c; // 未映射页 + 跨 16B 边界偏移
    let mut unmapped_healed = false;
    let fault = loop {
        match run_hosted(&mut execution, &space, &unmapped_exec, &mut unmapped_frame) {
            NativeOutcome::TsoUnaligned { block } => {
                unmapped_healed = true;
                assert!(code.record_tso_unaligned(block, unmapped_frame.pc).unwrap());
                unmapped_exec =
                    publish_x64_with_tso(&mut code, &unmapped_source, target, SoftMmuMode::Direct);
            }
            NativeOutcome::NativeFault { fault, .. } => break fault,
            other => panic!("unmapped unaligned access must deliver SIGSEGV: {other:?}"),
        }
    };
    assert_eq!(unmapped_healed, host.lrcpc());
    assert_eq!(fault.signal(), libc::SIGSEGV);
    assert_eq!(fault.address(), 0x2_000c);
    // 5. Full 档位非对齐 128 位 SIMD（movups xmm0, [rdi]; movups [rsi], xmm0）在 +4 偏移自愈或直接通过。
    let full_target = host_x64_tso_target(X64TsoMode::Full);
    let simd_addr = H16K + 0x104;
    let simd_val: [u8; 16] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    // SAFETY: 映射内 16 字节可写区间。
    unsafe {
        std::ptr::copy_nonoverlapping(
            simd_val.as_ptr(),
            translate(&space, simd_addr) as *mut u8,
            16,
        );
    }
    let simd_source = Source::new(
        Isa::X64,
        0xc000,
        [0x0f, 0x10, 0x07, 0x0f, 0x11, 0x06].as_slice(),
    )
    .unwrap();
    let mut simd_exec =
        publish_x64_with_tso(&mut code, &simd_source, full_target, SoftMmuMode::Direct);
    let mut simd_frame = Frame::new(Isa::X64);
    simd_frame.pc = 0xc000;
    simd_frame.gpr[7] = simd_addr;
    simd_frame.gpr[6] = simd_addr + 32;
    let mut simd_heals = 0usize;
    loop {
        match run_hosted(&mut execution, &space, &simd_exec, &mut simd_frame) {
            NativeOutcome::TsoUnaligned { block } => {
                simd_heals += 1;
                assert!(simd_heals <= 2, "SIMD unaligned self-heal must converge");
                assert!(code.record_tso_unaligned(block, simd_frame.pc).unwrap());
                simd_exec =
                    publish_x64_with_tso(&mut code, &simd_source, full_target, SoftMmuMode::Direct);
            }
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Fallthrough)) => break,
            other => panic!("unexpected Full SIMD outcome: {other:?}"),
        }
    }
    assert_eq!(simd_heals, if host.lrcpc3() { 2 } else { 0 });
    assert_eq!(simd_frame.q[0], simd_val);
    let mut simd_out = [0u8; 16];
    // SAFETY: 映射内 16 字节可读区间。
    unsafe {
        std::ptr::copy_nonoverlapping(
            translate(&space, simd_addr + 32) as *const u8,
            simd_out.as_mut_ptr(),
            16,
        );
    }
    assert_eq!(simd_out, simd_val);

    // 6. publish_transient 同样尊重 tso_unaligned_pcs（写故障单步重试不会退回 LDAPR/STLR）。
    let mut x64_code = Code::new(target, Code::ARENA_BYTES, None).unwrap();
    x64_code.record_tso_unaligned(None, 0xd000).unwrap();
    let transient = x64_code
        .publish_transient(Source::new(Isa::X64, 0xd000, [0x48, 0x89, 0x16].as_slice()).unwrap())
        .unwrap();
    let transient_words: Vec<u32> = transient
        .code_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert!(
        transient_words.contains(&0xd503_3bbf), // DMB ISH
        "publish_transient must compile tso_unaligned PC as Half-Barrier: {transient_words:08x?}"
    );
    eprintln!(
        "TSO unaligned self-heal: direct_heals={healed_hits}, alias_heals={alias_heals}, single_step_healed={step_healed}, simd_heals={simd_heals}"
    );
}

#[test]
fn state_entry_and_single_step_wire_tso_unaligned_pcs_end_to_end() {
    use crate::{
        abi::{PROTOCOL_BYTES, STUB_END, STUB_START},
        bootstrap::Bootstrap,
        runtime::{
            hosted::state::{Entry, SingleStepArtifact, State},
            protocol::ProtocolRegion,
        },
    };
    use std::sync::atomic::AtomicU32;

    let memfd =
        rustix::fs::memfd_create(c"shim-test-tso-state", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&memfd, PROTOCOL_BYTES).unwrap();
    let files = Arc::new(Table::seeded(1, 1, Arc::new(memfd)).unwrap());
    let mut space =
        AddressSpace::new(8 * PAGE as usize, STUB_START..STUB_END, Arc::clone(&files)).unwrap();
    let resource = files.get(1).unwrap();
    // SAFETY: 测试独占 `space`，协议 memfd 已截断为 `PROTOCOL_BYTES`。
    let protocol = unsafe { ProtocolRegion::map(&mut space, 1, 0, &resource, 0) }.unwrap();
    let target = host_x64_tso_target(X64TsoMode::ScalarTso);
    let state = State::new(Bootstrap::default(), space, protocol, files, target, None).unwrap();

    // 0x1000: mov [rsi], rdx (48 89 16); 0x2000: 数据页（+0x0c 跨 16B 边界）。
    let code_page = 0x1000u64;
    let data_page = 0x2000u64;
    {
        let mut guard = state.space.lock().unwrap();
        let rwx = (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) as u64;
        let flags = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
        // SAFETY: 测试独占地址空间，尚无执行线程。
        unsafe {
            guard.map([code_page, PAGE, rwx, flags, 0, 0]).unwrap();
            guard
                .map([data_page, PAGE, RW as u64, flags, 0, 0])
                .unwrap();
            guard.write_guest_bytes(code_page, &[0x48, 0x89, 0x16, 0x0f, 0x05]);
        }
    }

    let mut execution = ExecutionThread::new().unwrap();
    let x64_features = AtomicU32::new(0);
    let mut frame = Frame::new(Isa::X64);
    frame.pc = code_page;
    frame.gpr[6] = data_page + 0x0c;
    frame.gpr[2] = 0xcafe_babe_dead_beef;
    frame.window_size = 8 * PAGE;
    frame.x64_features = (&raw const x64_features) as u64;

    // 首次经 State::entry 编译（STLR/STLUR）触发 BUS_ADRALN -> TsoUnaligned，登记并重编为 Half-Barrier 后成功。
    let mut healed = false;
    loop {
        let Entry::Code(exec, base, tables) = state
            .entry(&mut execution, frame.pc, Isa::X64, None)
            .unwrap()
        else {
            panic!("expected compiled entry for x64 store");
        };
        // SAFETY: 测试独占 State 与执行线程。
        match unsafe {
            execution
                .execute_hosted(&exec, &mut frame, base, Some(&tables), None, false)
                .unwrap()
        } {
            NativeOutcome::TsoUnaligned { block } => {
                assert!(!healed, "State::entry must heal in one recompile");
                healed = true;
                assert!(
                    state
                        .code
                        .lock()
                        .unwrap()
                        .record_tso_unaligned(block, frame.pc)
                        .unwrap()
                );
            }
            NativeOutcome::Stop(Stop::Boundary(ExitKind::Syscall)) => break,
            other => panic!("unexpected State::entry outcome: {other:?}"),
        }
    }
    assert!(healed);
    assert_eq!(frame.pc, code_page + 5);
    let stored_base = state.space.lock().unwrap().window_base().unwrap();
    // SAFETY: 测试独占数据页，地址位于已映射的 RW 页内。
    let stored_val = unsafe { ((stored_base + data_page + 0x0c) as *const u64).read_unaligned() };
    assert_eq!(stored_val, 0xcafe_babe_dead_beef);
    // 校验 compile_single_step_soft_mmu 同步读取 tso_unaligned_pcs 并生成 Half-Barrier（含 DMB ISH）。
    let SingleStepArtifact::Compiled(step_artifact) = state
        .compile_single_step_soft_mmu(code_page, Isa::X64)
        .unwrap()
    else {
        panic!("expected compiled SingleStepArtifact for healed x64 store");
    };
    let step_words: Vec<u32> = step_artifact
        .code()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert!(
        step_words.contains(&0xd503_3bbf),
        "compile_single_step_soft_mmu must emit Half-Barrier DMB ISH for healed PC"
    );
}
