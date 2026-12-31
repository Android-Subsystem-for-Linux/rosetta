//! x64 14 字节快进跳板运行时回归（直接运行于 `qemu-aarch64` 与真机）：
//! - 目标页位于 `native_code_bitmap`：跳过 4 条序言直返 `NativeTarget(target)`，绝不覆盖
//!   `[rsp+0x20]`、`[rsp-8]` 与 `rax`（覆盖 packed 与非 packed 入场）；
//! - 动态翻转位图、`native_code_bitmap == 0`、`native_code_va_limit` 截断、4 KiB / 16 KiB Uniform
//!   稀疏未映射位图页：直落执行全部 4 条序言指令（`[rsp+0x20] == rbx`、`rax == rsp`）；
//! - 块内尾跳入 16 B 对齐 14 B 跳板（`position > 0`）：保留前序指令 RFLAGS 且跳过序言写栈；
//! - 16 KiB `page_table` M2 驻留与已淘汰别名槽：驻留命中/未中纯汇编处理，已淘汰槽安全退回
//!   `ExitKind::ExecutionNativeTrampoline` 且不破坏调用方栈；
//! - `SHC3` 跨页重定位实跑 + 14 字节任意位热补丁 `Code::validate` 失效撤销。
use super::*;
use crate::{
    backend::CachedPackage,
    frontend::{Block, Scan},
    runtime::memory::subpage::SubpageTable,
    soft_mmu::{PTE_ALIAS_RESIDENT, PTE_LOGICAL_R, PTE_MAPPED},
};

const STACK_CANARY: u64 = 0x1313_1313_1313_1313;
const BELOW_RSP_CANARY: u64 = 0x5555_6666_7777_8888;
const PROBE_RBX: u64 = 0xdead_b000;
const PROBE_RAX: u64 = 0xaaaa_bbbb_cccc_dddd;
const ALIAS_PAGE: u64 = 0x1_4000;

fn make_fast_forward_bytes(entry_pc: u64, target_pc: u64) -> [u8; 14] {
    let rel = i32::try_from(i128::from(target_pc) - i128::from(entry_pc + 14)).unwrap();
    let mut bytes = [
        0x48, 0x8b, 0xc4, // mov rax, rsp
        0x48, 0x89, 0x58, 0x20, // mov qword ptr [rax + 0x20], rbx
        0x55, // push rbp
        0x5d, // pop rbp
        0xe9, // jmp rel32
        0, 0, 0, 0,
    ];
    bytes[10..14].copy_from_slice(&rel.to_le_bytes());
    bytes
}

fn seed_stack_canaries(fixture: &PackedFixture) {
    fixture.write(X64_STACK + 0x20, &STACK_CANARY.to_le_bytes());
    fixture.write(X64_STACK - 8, &BELOW_RSP_CANARY.to_le_bytes());
}

fn trampoline_caller(fixture: &PackedFixture, pc: u64, features: &AtomicU32) -> Frame {
    let mut state = fixture.packed_caller(pc, features);
    state.gpr[0] = PROBE_RAX;
    state.gpr[3] = PROBE_RBX;
    state.gpr[4] = X64_STACK;
    state.gpr[5] = 0x5050_5050;
    state
}

fn set_bitmap_bit(fixture: &PackedFixture, base_addr: u64, target_pc: u64, enabled: bool) {
    let byte_off = target_pc >> 15;
    let bit = if enabled {
        1u8 << ((target_pc >> 12) & 7)
    } else {
        0
    };
    fixture.write(base_addr + byte_off, &[bit]);
}

fn verify_unpacked_native_hit(
    fixture: &mut PackedFixture,
    enter: &Executable,
    features: &AtomicU32,
) {
    seed_stack_canaries(fixture);
    let mut regs = ExecutionRegisters::default();
    regs.gpr[0] = PROBE_RAX;
    regs.gpr[3] = PROBE_RBX;
    regs.gpr[4] = X64_STACK;
    regs.flags = 0x202;
    regs.pc = CALLEE;
    fixture.write(REGISTERS, regs.as_bytes());
    let mut unpacked = frame(Isa::A64);
    unpacked.pc = IMAGE + EXECUTION_ENTER as u64;
    unpacked.sp = STATE + 0x900;
    unpacked.gpr[0] = VIEW;
    unpacked.gpr[30] = LAST;
    unpacked.window_size = CAPACITY as u64;
    unpacked.x64_features = std::ptr::from_ref(features) as u64;
    unpacked.native_code_bitmap = BITMAP;
    unpacked.native_code_va_limit = CAPACITY as u64;
    let Stop::Fault(fault) = fixture.execute(enter, &mut unpacked) else {
        panic!("unpacked fast-forward NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            unpacked.pc,
            unpacked.gpr[0],
            unpacked.gpr[1],
            fixture.read::<u64>(X64_STACK + 0x20),
            fixture.read::<ExecutionRegisters>(REGISTERS).gpr[0],
        ),
        (
            libc::SIGTRAP,
            LAST,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            STACK_CANARY,
            PROBE_RAX,
        )
    );
}

fn verify_dynamic_bitmap_fallback_and_reenable(
    fixture: &mut PackedFixture,
    packed: &Executable,
    features: &AtomicU32,
) {
    set_bitmap_bit(fixture, BITMAP, NATIVE_TARGET, false);
    seed_stack_canaries(fixture);
    let mut cleared = trampoline_caller(fixture, CALLEE, features);
    assert_eq!(
        fixture.execute(packed, &mut cleared),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(
        (
            cleared.isa(),
            cleared.pc,
            cleared.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (Isa::X64, NATIVE_TARGET, X64_STACK, PROBE_RBX)
    );

    set_bitmap_bit(fixture, BITMAP, NATIVE_TARGET, true);
    for (bitmap, va_limit) in [(0u64, CAPACITY as u64), (BITMAP, NATIVE_TARGET)] {
        seed_stack_canaries(fixture);
        let mut fallback = trampoline_caller(fixture, CALLEE, features);
        fallback.native_code_bitmap = bitmap;
        fallback.native_code_va_limit = va_limit;
        assert_eq!(
            fixture.execute(packed, &mut fallback),
            Stop::Boundary(ExitKind::Jump)
        );
        assert_eq!(
            (
                fallback.pc,
                fallback.gpr[0],
                fixture.read::<u64>(X64_STACK + 0x20),
            ),
            (NATIVE_TARGET, X64_STACK, PROBE_RBX)
        );
    }

    seed_stack_canaries(fixture);
    let mut reenabled = trampoline_caller(fixture, CALLEE, features);
    let Stop::Fault(fault) = fixture.execute(packed, &mut reenabled) else {
        panic!("re-enabled fast-forward must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            reenabled.gpr[19],
            reenabled.gpr[20],
            reenabled.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (
            libc::SIGTRAP,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            PROBE_RAX,
            STACK_CANARY,
        )
    );
}

#[test]
fn fast_forward_trampoline_skips_prologue_when_native_and_toggles_dynamically() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let enter = fixture.publish_entry(EXECUTION_ENTER);
    let features = AtomicU32::new(0);
    fixture.publish_x64(CALLEE, &make_fast_forward_bytes(CALLEE, NATIVE_TARGET));

    // 1. packed 命中 native_code_bitmap：直接返回 NativeTarget，不碰 [rsp+0x20]/[rsp-8]/rax。
    seed_stack_canaries(&fixture);
    let mut state = trampoline_caller(&fixture, CALLEE, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut state) else {
        panic!("packed fast-forward NativeTarget must reach caller BRK: {state:?}");
    };
    assert_eq!(
        (
            fault.signal(),
            state.isa(),
            state.pc,
            state.gpr[19],
            state.gpr[20],
            state.gpr[0],
            state.gpr[3],
            state.gpr[4],
        ),
        (
            libc::SIGTRAP,
            Isa::A64,
            LAST,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            PROBE_RAX,
            PROBE_RBX,
            X64_STACK,
        )
    );
    assert_eq!(fixture.read::<u64>(X64_STACK + 0x20), STACK_CANARY);
    assert_eq!(fixture.read::<u64>(X64_STACK - 8), BELOW_RSP_CANARY);

    // 2. 非 packed EXECUTION_ENTER 命中：同样跳过序言、保全 [rsp+0x20] 与 rax。
    verify_unpacked_native_hit(&mut fixture, &enter, &features);

    // 3. 同一份已编译产物：动态清除目标位、关闭位图、VA 上界钳位与恢复置位。
    verify_dynamic_bitmap_fallback_and_reenable(&mut fixture, &packed, &features);
}

fn run_subpage_call(
    fixture: &mut PackedFixture,
    packed: &Executable,
    features: &AtomicU32,
    page_table: &[u64],
) -> (Stop, Frame) {
    seed_stack_canaries(fixture);
    let mut state = trampoline_caller(fixture, CALLEE, features);
    state.page_table = page_table.as_ptr() as u64;
    let stop = fixture.execute(packed, &mut state);
    (stop, state)
}

fn verify_subpage_bitmap_pte(
    fixture: &mut PackedFixture,
    packed: &Executable,
    features: &AtomicU32,
) {
    let host_page = fixture.space.host_page_size();
    let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
    let anon = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
    // SAFETY: 夹具独占窗口，`ALIAS_PAGE` 充当 M2 别名槽后备页，主窗口 `BITMAP` 保持未映射。
    unsafe { fixture.space.map([ALIAS_PAGE, host_page, rw, anon, 0, 0]) }.unwrap();

    let mut page_table = vec![0u64; CAPACITY >> 12];
    let bitmap_vpn = (BITMAP >> 12) as usize;
    let base = fixture.base();

    // 1. 16 KiB Uniform 稀疏未映射位图页（pte == 0）：纯汇编直接回退序言，不退 Rust。
    let (stop, state) = run_subpage_call(fixture, packed, features, &page_table);
    assert_eq!(stop, Stop::Boundary(ExitKind::Jump));
    assert_eq!(
        (
            state.pc,
            state.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20)
        ),
        (NATIVE_TARGET, X64_STACK, PROBE_RBX)
    );

    // 2. M2 驻留别名槽且目标位置位：纯汇编跳过序言直达 NativeTarget。
    set_bitmap_bit(fixture, ALIAS_PAGE, NATIVE_TARGET, true);
    page_table[bitmap_vpn] = SubpageTable::make_pte(
        base,
        bitmap_vpn,
        Some(base + ALIAS_PAGE),
        PTE_MAPPED | PTE_ALIAS_RESIDENT | PTE_LOGICAL_R,
    );
    let (Stop::Fault(fault), m2_hit) = run_subpage_call(fixture, packed, features, &page_table)
    else {
        panic!("M2 resident bitmap hit must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            m2_hit.gpr[19],
            m2_hit.gpr[20],
            m2_hit.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (
            libc::SIGTRAP,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            PROBE_RAX,
            STACK_CANARY,
        )
    );

    // 3. M2 驻留别名槽且目标位清零：纯汇编直落执行序言。
    set_bitmap_bit(fixture, ALIAS_PAGE, NATIVE_TARGET, false);
    let (stop, _) = run_subpage_call(fixture, packed, features, &page_table);
    assert_eq!(stop, Stop::Boundary(ExitKind::Jump));
    assert_eq!(fixture.read::<u64>(X64_STACK + 0x20), PROBE_RBX);

    // 4. M2 已淘汰别名槽（PTE_ALIAS_RESIDENT == 0）：绝不误执行序言，退回 ExecutionNativeTrampoline。
    set_bitmap_bit(fixture, ALIAS_PAGE, NATIVE_TARGET, true);
    page_table[bitmap_vpn] =
        SubpageTable::make_pte(base, bitmap_vpn, None, PTE_MAPPED | PTE_LOGICAL_R);
    let (stop, m2_evicted) = run_subpage_call(fixture, packed, features, &page_table);
    assert_eq!(stop, Stop::Boundary(ExitKind::ExecutionNativeTrampoline));
    assert_eq!(
        (
            m2_evicted.isa(),
            m2_evicted.pc,
            m2_evicted.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (Isa::X64, CALLEE, PROBE_RAX, STACK_CANARY)
    );
}

#[test]
fn fast_forward_trampoline_handles_sparse_intrablock_and_subpage_pte() {
    let mut fixture = PackedFixture::new();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);
    fixture.publish_x64(CALLEE, &make_fast_forward_bytes(CALLEE, NATIVE_TARGET));

    // 1. 4 KiB 稀疏未映射位图页：纯汇编直接回退原序言指令，不产生慢路径退场。
    seed_stack_canaries(&fixture);
    let mut sparse = trampoline_caller(&fixture, CALLEE, &features);
    assert_eq!(
        fixture.execute(&packed, &mut sparse),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(
        (
            sparse.isa(),
            sparse.pc,
            sparse.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (Isa::X64, NATIVE_TARGET, X64_STACK, PROBE_RBX)
    );

    // 2. 16 KiB page_table（Uniform 稀疏 / M2 驻留命中与未中 / M2 淘汰退慢路径）。
    verify_subpage_bitmap_pte(&mut fixture, &packed, &features);

    // 3. 块内尾跳入 16 B 对齐快进跳板（position > 0）：保留 sub 产生的完整 RFLAGS 并跳过序言。
    fixture.map_native_bitmap();
    let tail_caller = CALLEE + 0x100;
    let ff_pc = tail_caller + 0x20;
    let mut page_bytes = vec![0x90u8; 0x30];
    // 0x5100: sub rax, rdx; jmp +0x18 (0x5120)
    page_bytes[0..8].copy_from_slice(&[0x48, 0x29, 0xd0, 0xe9, 0x18, 0x00, 0x00, 0x00]);
    page_bytes[0x20..0x2e].copy_from_slice(&make_fast_forward_bytes(ff_pc, NATIVE_TARGET));
    let Scan::Complete(block) = Block::scan(
        tail_caller,
        Source::new(Isa::X64, tail_caller, page_bytes).unwrap(),
        target().guest_a64(),
    )
    .unwrap() else {
        panic!("intra-block fast-forward must scan completely");
    };
    let artifact = Compiler::compile_block(block, target()).unwrap();
    let code = fixture.arena.publish(&artifact).unwrap();
    fixture
        .arena
        .admit(code.isa(), code.entry(), code.native_entry())
        .unwrap();
    fixture.published.push(code);

    seed_stack_canaries(&fixture);
    let mut intrablock = fixture.packed_caller(tail_caller, &features);
    intrablock.gpr[3] = PROBE_RBX;
    intrablock.gpr[4] = X64_STACK;
    let Stop::Fault(fault) = fixture.execute(&packed, &mut intrablock) else {
        panic!("intra-block fast-forward NativeTarget must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            intrablock.gpr[19],
            intrablock.gpr[20],
            intrablock.gpr[21],
            intrablock.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (
            libc::SIGTRAP,
            ExecutionExit::NativeTarget as u64,
            NATIVE_TARGET,
            EXPECTED_SUB_RFLAGS,
            EXPECTED_SUB_RAX,
            STACK_CANARY,
        )
    );
}

fn publish_rebased_fast_forward(fixture: &mut PackedFixture, rebased_pc: u64, rebased_target: u64) {
    let orig = Compiler::compile(
        Source::new(
            Isa::X64,
            CALLEE,
            make_fast_forward_bytes(CALLEE, NATIVE_TARGET).to_vec(),
        )
        .unwrap(),
        target(),
    )
    .unwrap();
    let recovery = orig.encode_recovery().unwrap();
    let package = CachedPackage::from_compiled(orig, recovery).expect("SHC3 cacheable");
    let rebased_source = Source::new(
        Isa::X64,
        rebased_pc,
        make_fast_forward_bytes(rebased_pc, rebased_target).to_vec(),
    )
    .unwrap();
    let m = package
        .materialize(rebased_pc, rebased_source, Vec::new(), target())
        .expect("SHC3 page-aligned rebase must succeed");
    let exec = fixture.arena.publish_materialized(&m).unwrap();
    fixture
        .arena
        .admit(exec.isa(), exec.entry(), exec.native_entry())
        .unwrap();
    fixture.published.push(exec);
}

#[test]
fn fast_forward_trampoline_shc3_rebased_execution() {
    let mut fixture = PackedFixture::new();
    fixture.map_native_bitmap();
    let packed = fixture.publish_entry(EXECUTION_ENTER_PACKED);
    let features = AtomicU32::new(0);

    // SHC3 跨页重定位实跑（命中跳过序言，清位回退原序言）。
    let rebased_pc = CALLEE + 0x2000;
    let rebased_target = NATIVE_TARGET + 0x2000;
    publish_rebased_fast_forward(&mut fixture, rebased_pc, rebased_target);

    set_bitmap_bit(&fixture, BITMAP, rebased_target, true);
    seed_stack_canaries(&fixture);
    let mut hit = trampoline_caller(&fixture, rebased_pc, &features);
    let Stop::Fault(fault) = fixture.execute(&packed, &mut hit) else {
        panic!("SHC3 rebased fast-forward hit must reach caller BRK");
    };
    assert_eq!(
        (
            fault.signal(),
            hit.gpr[19],
            hit.gpr[20],
            hit.gpr[0],
            fixture.read::<u64>(X64_STACK + 0x20),
        ),
        (
            libc::SIGTRAP,
            ExecutionExit::NativeTarget as u64,
            rebased_target,
            PROBE_RAX,
            STACK_CANARY,
        )
    );

    set_bitmap_bit(&fixture, BITMAP, rebased_target, false);
    seed_stack_canaries(&fixture);
    let mut miss = trampoline_caller(&fixture, rebased_pc, &features);
    assert_eq!(
        fixture.execute(&packed, &mut miss),
        Stop::Boundary(ExitKind::Jump)
    );
    assert_eq!(
        (miss.pc, miss.gpr[0], fixture.read::<u64>(X64_STACK + 0x20)),
        (rebased_target, X64_STACK, PROBE_RBX)
    );
}
