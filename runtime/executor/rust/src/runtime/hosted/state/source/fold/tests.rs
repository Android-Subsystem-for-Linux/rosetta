use super::*;
use crate::{
    backend::ExitSlotKind,
    frontend::{Block, Scan},
    runtime::{RunControl, files::Table, hosted::code::Code, memory::AddressSpace},
    target::{A64Features, Target, X64AddressWidth},
};
use asl_abi_shim::{EXECUTION_BRIDGE_SLOTS, ExecutionBridge, ExecutionBridgeCache};
use zerocopy::IntoBytes;

const PAGE: u64 = AddressSpace::PAGE_SIZE;
const PLT: u64 = 0x1000;
const STUB: u64 = 0x2000;
const GOT: u64 = 0x9000;
const CACHE: u64 = 0x1_0000;
const A64_TARGET: u64 = 0x3_0000;

fn write_guest(space: &mut AddressSpace, address: u64, bytes: &[u8]) {
    if !bytes.is_empty() {
        let mut page = address & !(PAGE - 1);
        let end = address + bytes.len() as u64;
        while page < end {
            space.unwatch_code(page).unwrap();
            page += PAGE;
        }
    }
    // SAFETY: 测试独占已映射且解除写监视的可写 guest 页。
    unsafe { space.write_guest_bytes(address, bytes) };
}

fn setup_space() -> (crate::runtime::ExecutionThread, AddressSpace, Target) {
    let thread = crate::runtime::ExecutionThread::new().unwrap();
    let cache_bytes = (size_of::<ExecutionBridgeCache>() as u64).next_multiple_of(PAGE);
    let host_page = rustix::param::page_size();
    let capacity = ((CACHE + cache_bytes + PAGE) as usize).next_multiple_of(host_page);
    let mut space = AddressSpace::new(
        capacity,
        1 << 47..(1 << 47) + 4 * PAGE,
        Arc::new(Table::default()),
    )
    .unwrap();
    let rwx = (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) as u64;
    let rw = (libc::PROT_READ | libc::PROT_WRITE) as u64;
    let flags = (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64;
    for (page, len, prot) in [
        (PLT, PAGE, rwx),
        (STUB, PAGE, rwx),
        (GOT, PAGE, rw),
        (CACHE, cache_bytes, rw),
    ] {
        // SAFETY: 新地址空间独占映射，尚无执行者。
        unsafe { space.map([page, len, prot, flags, 0, 0]) }.unwrap();
    }
    let features = A64Features::new(false, false);
    let target = Target::new(features, features)
        .unwrap()
        .with_x64_address_width(X64AddressWidth::Bits48);
    (thread, space, target)
}

fn write_bridge_entry(space: &mut AddressSpace, pc: u64, target: u64) -> u64 {
    let slot = (pc >> 2) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
    let address = CACHE + slot * size_of::<ExecutionBridge>() as u64;
    let entry = ExecutionBridge {
        pc,
        seq: 0,
        target,
        continuation: pc + 1,
    };
    write_guest(space, address, entry.as_bytes());
    address
}

fn scan_x64(space: &AddressSpace, pc: u64, len: usize, target: Target) -> Block {
    let source = Source::new(Isa::X64, pc, space.read_code(pc, len).unwrap()).unwrap();
    let Scan::Complete(block) = Block::scan(pc, source, target.guest_a64()).unwrap() else {
        panic!("expected complete block at {pc:#x}");
    };
    block
}

fn fold_x64(space: &mut AddressSpace, pc: u64, len: usize, target: Target) -> Block {
    let block = scan_x64(space, pc, len, target);
    assert!(State::may_fold(&block));
    State::fold(space, CACHE, block).unwrap()
}

fn is_runnable(
    control: &RunControl,
    space: &AddressSpace,
    executable: &crate::runtime::Executable,
) -> bool {
    let _permit = control.enter().unwrap().unwrap();
    // SAFETY: 测试持有执行许可且已安装信号处置。
    unsafe { Code::runnable(space, executable) }
}

#[test]
fn may_fold_prefix_allows_endbr64_and_rejects_unrelated_f3_instructions() {
    assert!(State::may_fold_prefix(
        Isa::X64,
        &[0xf3, 0x0f, 0x1e, 0xfa, 0xff, 0x25]
    ));
    assert!(State::may_fold_prefix(Isa::X64, &[0xf3, 0x0f]));
    assert!(State::may_fold_prefix(Isa::X64, &[0xf3]));
    assert!(!State::may_fold_prefix(Isa::X64, &[0xf3, 0x90])); // pause
    assert!(!State::may_fold_prefix(Isa::X64, &[0xf3, 0x0f, 0x10, 0xc1])); // movss
}

#[test]
fn x64_plt_classic_and_cet_pierce_to_bridge_and_invalidate_on_edits() {
    let (_thread, mut space, target) = setup_space();
    let control = RunControl::default();
    let mut code = Code::new(target, Code::ARENA_BYTES, None).unwrap();

    write_guest(&mut space, STUB, &[0xcc, 0xc3]);
    write_guest(&mut space, GOT, &STUB.to_le_bytes());

    // 0. 惰性登记前首次折叠：缓存槽为空，不穿透但监视空槽，登记后自动失效并二次重编穿透。
    let classic_disp = (GOT - (PLT + 6)) as u32;
    let mut classic = [0xff, 0x25, 0, 0, 0, 0];
    classic[2..6].copy_from_slice(&classic_disp.to_le_bytes());
    write_guest(&mut space, PLT, &classic);
    let cold_folded = fold_x64(&mut space, PLT, classic.len(), target);
    assert!(cold_folded.source().reads().bridge().is_none());
    let cold_exec = code
        .publish_prepared(
            code.translator()
                .translate(cold_folded, target, false)
                .unwrap(),
        )
        .unwrap();
    assert!(is_runnable(&control, &space, &cold_exec));
    let slot_addr = write_bridge_entry(&mut space, STUB, A64_TARGET);
    assert!(!is_runnable(&control, &space, &cold_exec));

    // 1. 经典 PLT（jmp [got]）与 2. CET `.plt.sec`（endbr64; jmp [got]）均穿透至 bridge。
    let folded = fold_x64(&mut space, PLT, classic.len(), target);
    let bridge = folded
        .source()
        .reads()
        .bridge()
        .expect("classic PLT pierced");
    assert_eq!(
        (bridge.pc, bridge.target, bridge.continuation),
        (STUB, A64_TARGET, STUB + 1)
    );
    let cet_pc = PLT + 0x40;
    let cet_disp = (GOT - (cet_pc + 10)) as u32;
    let mut cet = [0xf3, 0x0f, 0x1e, 0xfa, 0xff, 0x25, 0, 0, 0, 0];
    cet[6..10].copy_from_slice(&cet_disp.to_le_bytes());
    write_guest(&mut space, cet_pc, &cet);
    let cet_folded = fold_x64(&mut space, cet_pc, cet.len(), target);
    assert_eq!(cet_folded.source().reads().bridge(), Some(bridge));

    let executable = code
        .publish_prepared(
            code.translator()
                .translate(cet_folded, target, false)
                .unwrap(),
        )
        .unwrap();
    assert!(Code::depends_on(&executable, GOT..GOT + 8));
    assert!(Code::depends_on(&executable, STUB..STUB + 1));
    assert!(Code::depends_on(&executable, slot_addr..slot_addr + 32));
    assert!(is_runnable(&control, &space, &executable));

    // 去掉 STUB 页 EXEC 权限、改写 0xcc、改写 GOT 或改写 bridge_cache 均须判失效。
    // SAFETY: 测试独占地址空间，尚无执行者。
    unsafe { space.protect(STUB, PAGE, libc::PROT_READ) }.unwrap();
    assert!(!is_runnable(&control, &space, &executable));
    // SAFETY: 同上；权限升级须经 map 替换。
    unsafe {
        space.map([
            STUB,
            PAGE,
            (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) as u64,
            (libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64,
            0,
            0,
        ])
    }
    .unwrap();
    write_guest(&mut space, STUB, &[0x90, 0xc3]);
    assert!(!is_runnable(&control, &space, &executable));
    write_guest(&mut space, STUB, &[0xcc, 0xc3]);
    write_guest(&mut space, GOT, &(STUB + 16).to_le_bytes());
    assert!(!is_runnable(&control, &space, &executable));
    write_guest(&mut space, GOT, &STUB.to_le_bytes());
    write_bridge_entry(&mut space, STUB, A64_TARGET + 4);
    assert!(!is_runnable(&control, &space, &executable));
}

#[test]
fn non_bridge_cet_plt_call_and_overlapping_got_stay_got_only() {
    let (_thread, mut space, target) = setup_space();
    write_guest(&mut space, STUB, &[0x90, 0xc3]); // 非 0xcc 的普通 x64 目标
    write_guest(&mut space, GOT, &STUB.to_le_bytes());
    write_bridge_entry(&mut space, STUB, A64_TARGET);

    // 1. 非 bridge 的 ENDBR64 + JMP [got]：仅折叠 GOT，不穿透。
    let disp = (GOT - (PLT + 10)) as u32;
    let mut cet = [0xf3, 0x0f, 0x1e, 0xfa, 0xff, 0x25, 0, 0, 0, 0];
    cet[6..10].copy_from_slice(&disp.to_le_bytes());
    write_guest(&mut space, PLT, &cet);
    let folded = fold_x64(&mut space, PLT, cet.len(), target);
    assert!(folded.source().reads().bridge().is_none());
    assert_eq!(folded.source().reads().u64_at(GOT), Some(STUB));

    // 2. ENDBR64 + CALL [got]（即使目标为 0xcc）：仅折叠 GOT，绝不穿透。
    write_guest(&mut space, STUB, &[0xcc, 0xc3]);
    let mut call = [0xf3, 0x0f, 0x1e, 0xfa, 0xff, 0x15, 0, 0, 0, 0];
    call[6..10].copy_from_slice(&disp.to_le_bytes());
    write_guest(&mut space, PLT, &call);
    let call_folded = fold_x64(&mut space, PLT, call.len(), target);
    assert!(call_folded.source().reads().bridge().is_none());
    let artifact = Compiler::compile_block(call_folded, target).unwrap();
    assert!(
        artifact
            .exit_slots()
            .iter()
            .all(|slot| slot.kind != ExitSlotKind::Data)
    );

    // 3. GOT 与目标 0xcc 区间重叠：安全退回仅折叠 GOT，不报错。
    let overlap_pc = STUB + 0xcc;
    write_guest(&mut space, overlap_pc, &overlap_pc.to_le_bytes());
    write_bridge_entry(&mut space, overlap_pc, A64_TARGET);
    let overlap_disp = (overlap_pc - (PLT + 6)) as u32;
    let mut overlap_jmp = [0xff, 0x25, 0, 0, 0, 0];
    overlap_jmp[2..6].copy_from_slice(&overlap_disp.to_le_bytes());
    write_guest(&mut space, PLT, &overlap_jmp);
    let overlap_folded = fold_x64(&mut space, PLT, overlap_jmp.len(), target);
    assert!(overlap_folded.source().reads().bridge().is_none());
    assert_eq!(
        overlap_folded.source().reads().u64_at(overlap_pc),
        Some(overlap_pc)
    );
}
